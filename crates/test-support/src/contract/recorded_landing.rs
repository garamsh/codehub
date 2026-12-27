//! Landing through source control with its record in the ledger (ADR 0115, "A landing" and
//! "Answers"; ADR 0128): what an attempt asked again answers, and what a landing rests on.

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;

use crate::contract::landings::{Refusing, id};
use crate::contract::permissions::{add_member, grant, revoke};
use crate::contract::{Deployment, MAX_UPLOAD_SIZE, Repo, draft};
use app::domain::ledger::changeset::Change;
use app::domain::ledger::merge::FileConflict;
use app::domain::organisation::principal::Caller;
use app::domain::store::file::{File, FileKind};
use app::domain::store::path::Path;
use app::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, AuthorisationError, Decision, OUTSIDE_LIMIT, Resource,
};
use app::port::driven::organisation::membership::Access;
use app::port::driving::organisation::AccessError;
use app::port::driving::workspaces::source_control::{
    LandError, Landed, Landing, PathConflict, SourceControl, SourceControlError,
};
use app::use_case::ledger::landing_attempts::LandingAttempts;
use app::use_case::workspaces::source_control::{SourceControlAdapters, SourceControlService};
use ledger::domain::body::Permissions;
use ledger::domain::chain::breaks;
use ledger::domain::digest::CommitName;
use ledger::domain::field::{Count, Id, Text};
use ledger::domain::landing::{Grounds, Landing as Recording, MAIN};
use ledger::domain::record::{How, MoveRecord, Recorded};
use ledger::port::driven::landings::{Asked, Changed, Landings, Outcome};
use ledger::port::driven::ledger::{Attempt, LedgerError};

/// What is done around a move of `main`, given how many were asked before.
type Step = Box<dyn Fn(u32) -> BoxFuture<'static, ()> + Send + Sync>;

/// Landings that do something before and after each move of `main` they are asked for, and keep
/// what each was asked to record.
struct Between {
    inner: Arc<dyn Landings>,
    before: Step,
    after: Step,
    asked: AtomicU32,
    recorded: Mutex<Vec<Recording>>,
}

/// The step that does nothing.
fn nothing() -> Step {
    Box::new(|_| Box::pin(async {}))
}

impl Between {
    fn new(inner: Arc<dyn Landings>, before: Step, after: Step) -> Arc<Self> {
        Arc::new(Self {
            inner,
            before,
            after,
            asked: AtomicU32::new(0),
            recorded: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait::async_trait]
impl Landings for Between {
    async fn grounds(&self, asked: &Asked) -> Result<Grounds, LedgerError> {
        self.inner.grounds(asked).await
    }

    async fn land(&self, attempt: Attempt, landing: &Recording) -> Result<Outcome, LedgerError> {
        let asked = self.asked.fetch_add(1, Ordering::SeqCst);
        (self.before)(asked).await;
        self.recorded.lock().unwrap().push(landing.clone());
        let outcome = self.inner.land(attempt, landing).await;
        (self.after)(asked).await;
        outcome
    }

    async fn arrived_at(
        &self,
        repository: Count,
        commit: &CommitName,
    ) -> Result<Option<Count>, LedgerError> {
        self.inner.arrived_at(repository, commit).await
    }
}

/// Landings whose first answer to a move is lost, though the move was made.
struct LosesTheFirstAnswer(Arc<dyn Landings>, AtomicU32);

#[async_trait::async_trait]
impl Landings for LosesTheFirstAnswer {
    async fn grounds(&self, asked: &Asked) -> Result<Grounds, LedgerError> {
        self.0.grounds(asked).await
    }

    async fn land(&self, attempt: Attempt, landing: &Recording) -> Result<Outcome, LedgerError> {
        let outcome = self.0.land(attempt, landing).await?;
        if self.1.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(LedgerError::Unknown("the connection broke".to_owned()));
        }
        Ok(outcome)
    }

    async fn arrived_at(
        &self,
        repository: Count,
        commit: &CommitName,
    ) -> Result<Option<Count>, LedgerError> {
        self.0.arrived_at(repository, commit).await
    }
}

/// An authorisation decision of an outside: the harness's, save that no one reads what is below
/// `hidden`, and that it counts what it was asked.
struct Outside {
    inner: Arc<dyn AuthorisationDecision>,
    hidden: Option<Path>,
    asked: AtomicU32,
}

#[async_trait::async_trait]
impl AuthorisationDecision for Outside {
    async fn decide(
        &self,
        subject: &Caller,
        action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if let (Action::Read, Resource::Path { path, .. }) = (action, resource)
            && Some(path) == self.hidden.as_ref()
        {
            return Ok(Decision::Deny);
        }
        self.inner.decide(subject, action, resource).await
    }
}

impl Outside {
    fn over<H: Deployment>(harness: &H, hidden: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            inner: harness.authorisation().clone(),
            hidden: hidden.map(|path| path.parse().unwrap()),
            asked: AtomicU32::new(0),
        })
    }
}

/// Source control over the harness's adapters, with `landings` and `authorisation` for its own.
fn over<H: Deployment>(
    harness: &H,
    landings: Arc<dyn Landings>,
    authorisation: Arc<dyn AuthorisationDecision>,
) -> SourceControlService {
    SourceControlService::new(
        SourceControlAdapters {
            objects: harness.objects().clone(),
            incoming: harness.objects().clone(),
            holds: harness.holds().clone(),
            log: harness.log().clone(),
            derived: harness.derived().clone(),
            commits: harness.commits().clone(),
            landings,
            drafts: harness.drafts().clone(),
            cache_refs: harness.cache_refs().clone(),
            queue: harness.queue().clone(),
            releases: harness.releases().clone(),
            directory: harness.directory().clone(),
            authorisation,
            definitions: harness.definitions().clone(),
        },
        MAX_UPLOAD_SIZE,
    )
    .with_landing_attempts(LandingAttempts::new(NonZeroU32::new(3).unwrap()))
}

/// The attempt id numbered `n`.
fn attempt(n: u8) -> Id {
    format!("01890a5d-ac96-774b-bcce-b302099a80{n:02x}")
        .parse()
        .unwrap()
}

/// Lands `caller`'s draft `name` through `service` as the attempt `id`.
async fn land_as<H: Deployment>(
    service: &SourceControlService,
    repo: &Repo<'_, H>,
    caller: &Caller,
    name: &str,
    id: Option<Id>,
) -> Result<Landed, LandError> {
    let landing = Landing {
        message: name.to_owned(),
        timestamp: 0,
    };
    let landed = service
        .land(caller, repo.id, &draft(name), landing, id)
        .await;
    landed.map_err(|error| {
        if let SourceControlError::Land(error) = error {
            error
        } else {
            panic!("{error}")
        }
    })
}

/// The moves of `main` of `repo`, whose digests and order hold.
async fn moves<H: Deployment>(repo: &Repo<'_, H>) -> Vec<Recorded<MoveRecord>> {
    let of = Count::new(repo.id.value()).unwrap();
    let ledger = repo.harness.ledger();
    let moves = ledger
        .moves(of, &Text::from(MAIN), Count::ZERO)
        .await
        .unwrap();
    assert_eq!(breaks(&moves), Vec::new());
    moves
}

/// An attempt that landed answers the same when it is asked again, though more was recorded into
/// its workspace as it landed: that stays in the workspace, open, and lands with an attempt of its
/// own.
pub async fn an_attempt_asked_again_leaves_what_was_recorded_since<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let work = draft("work");
    repo.stage(&ada, &work, &[("a", "a1\n")]).await;
    let late = repo.upload_for(&ada, &work, "b1\n").await;
    let recording = {
        let (service, ada, id) = (Arc::new(harness.source_control()), ada.clone(), repo.id);
        Box::new(move |_| -> BoxFuture<'static, ()> {
            let (service, ada) = (Arc::clone(&service), ada.clone());
            Box::pin(async move {
                let file = File {
                    chunked: false,
                    kind: FileKind::Regular,
                    content: late,
                };
                service
                    .stage(
                        &ada,
                        id,
                        &draft("work"),
                        "b".parse().unwrap(),
                        Change::File(file),
                        Vec::new(),
                    )
                    .await
                    .unwrap();
            })
        })
    };
    let landings = Between::new(harness.landings(), nothing(), recording);
    let racing = over(&harness, landings.clone(), harness.authorisation().clone());

    let landed = land_as(&racing, &repo, &ada, "work", Some(attempt(1)))
        .await
        .unwrap();
    assert_eq!(landed.attempt, attempt(1));
    assert_eq!((landed.position, landed.version), (1, 1));
    let service = harness.source_control();
    let again = land_as(&service, &repo, &ada, "work", Some(attempt(1))).await;

    assert_eq!(again, Ok(landed));
    assert_eq!(repo.main().await, Some(landed.changeset));
    assert_eq!(repo.read("b").await, None);
    let open = service.workspace(&ada, repo.id, &work).await.unwrap();
    let paths: Vec<String> = open
        .changes
        .iter()
        .map(|changed| changed.path.to_string())
        .collect();
    assert_eq!(paths, ["a", "b"]);
    assert_eq!(moves(&repo).await.len(), 1);

    // The control: a new attempt lands the rest.
    let rest = land_as(&service, &repo, &ada, "work", Some(attempt(2)))
        .await
        .unwrap();
    assert_eq!(rest.position, 2);
    assert_eq!(repo.read("b").await.as_deref(), Some("b1\n"));
}

/// An attempt whose workspace is closed and whose caller may write no more answers what it did;
/// for another workspace the id is refused, and another principal's same id is an attempt of its
/// own.
pub async fn an_attempt_is_its_principals_and_its_workspaces<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bob = harness.caller("bob").await;
    add_member(&harness, &ada, &bob).await;
    grant(&harness, &ada, &bob, Access::Read).await;
    grant(&harness, &ada, &bob, Access::Write).await;
    let service = harness.source_control();
    repo.stage(&bob, &draft("one"), &[("a", "a1\n")]).await;
    repo.stage(&bob, &draft("two"), &[("b", "b1\n")]).await;
    let landed = land_as(&service, &repo, &bob, "one", Some(attempt(1)))
        .await
        .unwrap();

    let again = land_as(&service, &repo, &bob, "one", Some(attempt(1))).await;
    assert_eq!(again, Ok(landed));
    // One that is open, one that never was.
    for name in ["two", "three"] {
        let other = land_as(&service, &repo, &bob, name, Some(attempt(1))).await;
        assert_eq!(other, Err(LandError::AttemptReused), "{name}");
    }
    revoke(&harness, &ada, &bob, Access::Write).await;
    let again = land_as(&service, &repo, &bob, "one", Some(attempt(1))).await;
    assert_eq!(again, Ok(landed));
    let denied = land_as(&service, &repo, &bob, "two", Some(attempt(2))).await;
    assert!(
        matches!(
            denied,
            Err(LandError::Access(AccessError::PathsDenied { .. }))
        ),
        "{denied:?}"
    );
    assert_eq!(moves(&repo).await.len(), 1);

    repo.stage(&ada, &draft("one"), &[("c", "c1\n")]).await;
    let own = land_as(&service, &repo, &ada, "one", Some(attempt(1)))
        .await
        .unwrap();
    assert_eq!(own.position, 2);
}

/// A draft that changes nothing lands for nobody, whatever they may write, and is told so to those
/// who may read the repository alone; an attempt that landed says what it did first, though the
/// workspace open under its name since changes nothing.
pub async fn a_draft_that_changes_nothing_is_refused_unless_its_attempt_landed<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bob = harness.caller("bob").await;
    let service = harness.source_control();
    let work = draft("work");
    repo.stage(&ada, &work, &[("a", "a1\n")]).await;
    let landed = land_as(&service, &repo, &ada, "work", Some(attempt(1)))
        .await
        .unwrap();
    // To whoever may not read it the repository is not there.
    let landing = Landing {
        message: String::new(),
        timestamp: 0,
    };
    assert_eq!(
        service.land(&bob, repo.id, &work, landing, None).await,
        Err(SourceControlError::Access(AccessError::RepositoryNotFound(
            repo.id
        )))
    );
    add_member(&harness, &ada, &bob).await;
    grant(&harness, &ada, &bob, Access::Read).await;
    grant(&harness, &ada, &bob, Access::Write).await;
    for caller in [&ada, &bob] {
        service
            .open_workspace(caller, repo.id, &work)
            .await
            .unwrap();
    }
    // Whoever may only read is told the same.
    crate::contract::permissions::revoke_through(
        &crate::contract::permissions::members(&harness),
        &ada,
        &bob,
        Access::Write,
    )
    .await;

    for caller in [&ada, &bob] {
        assert_eq!(
            land_as(&service, &repo, caller, "work", Some(attempt(2))).await,
            Err(LandError::NothingChanged)
        );
    }
    let again = land_as(&service, &repo, &ada, "work", Some(attempt(1))).await;

    assert_eq!(again, Ok(landed));
    assert_eq!(repo.main().await, Some(landed.changeset));
    assert_eq!(moves(&repo).await.len(), 1);

    // The control: a path `main` has the same already is one the draft changes.
    repo.stage(&ada, &work, &[("a", "a1\n")]).await;
    let same = land_as(&service, &repo, &ada, "work", Some(attempt(2))).await;
    assert_eq!(same.unwrap().position, 2);
}

/// A permission taken away once the landing was judged refuses it, and nothing lands.
pub async fn a_permission_taken_away_before_the_move_refuses_the_landing<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bob = harness.caller("bob").await;
    add_member(&harness, &ada, &bob).await;
    grant(&harness, &ada, &bob, Access::Read).await;
    grant(&harness, &ada, &bob, Access::Write).await;
    repo.stage(&bob, &draft("work"), &[("a", "a1\n")]).await;
    let revoking = {
        let (members, ada, bob) = (
            Arc::new(crate::contract::permissions::members(&harness)),
            ada.clone(),
            bob.clone(),
        );
        Box::new(move |asked| -> BoxFuture<'static, ()> {
            let (members, ada, bob) = (Arc::clone(&members), ada.clone(), bob.clone());
            Box::pin(async move {
                if asked == 0 {
                    crate::contract::permissions::revoke_through(
                        &members,
                        &ada,
                        &bob,
                        Access::Write,
                    )
                    .await;
                }
            })
        })
    };
    let landings = Between::new(harness.landings(), revoking, nothing());
    let service = over(&harness, landings.clone(), harness.authorisation().clone());

    let refused = land_as(&service, &repo, &bob, "work", None).await;

    assert_eq!(
        refused,
        Err(LandError::Access(AccessError::PathsDenied {
            access: Access::Write,
            paths: ["a".parse().unwrap()].into(),
        }))
    );
    assert_eq!(repo.main().await, None);
    assert_eq!(moves(&repo).await, Vec::new());

    // The control: where it is given back the same workspace lands.
    grant(&harness, &ada, &bob, Access::Write).await;
    let landed = land_as(&service, &repo, &bob, "work", None).await.unwrap();
    assert_eq!(repo.main().await, Some(landed.changeset));
}

/// Under an outside a landing records each question that allowed it, holds the move to
/// [`OUTSIDE_LIMIT`] from when it was asked, and asks again where the answer is not the newest.
pub async fn an_outsides_answers_are_recorded_and_grow_old<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("work"), &[("a", "1\n"), ("b", "1\n")])
        .await;
    repo.stage(&ada, &draft("more"), &[("c", "1\n")]).await;
    let outside = Outside::over(&harness, None);
    let landings = Between::new(harness.landings(), nothing(), nothing());
    let service = over(&harness, landings.clone(), outside.clone());

    land_as(&service, &repo, &ada, "work", None).await.unwrap();

    let recorded = landings.recorded.lock().unwrap().clone();
    let [recording] = recorded.as_slice() else {
        panic!("{recorded:?}");
    };
    let Permissions::Questions(questions) = &recording.used.permissions else {
        panic!("{:?}", recording.used);
    };
    let paths: Vec<Option<&Text>> = questions
        .iter()
        .map(|question| question.path.as_ref())
        .collect();
    assert_eq!(paths, [Some(&Text::from("a")), Some(&Text::from("b"))]);
    for question in questions {
        assert_eq!(question.principal, id(ada.principal().id()));
        assert!(question.allowed);
        assert!(question.asked_at <= recording.grounds.now);
        let until = recording.answers_until.unwrap().unix_micros();
        let limit = i64::try_from(OUTSIDE_LIMIT.as_micros()).unwrap();
        assert_eq!(until - question.asked_at.unix_micros(), limit);
    }

    // The ledger finds the answer too old once, so it is asked for again.
    let before = outside.asked.load(Ordering::SeqCst);
    let old = Refusing::new(harness.landings(), 1, |_| {
        Ok(Outcome::Changed(Changed::Permissions))
    });
    let service = over(&harness, old.clone(), outside.clone());
    land_as(&service, &repo, &ada, "more", None).await.unwrap();
    assert_eq!(old.asked.load(Ordering::SeqCst), 2);
    // Reading the repository, then the one path twice.
    assert_eq!(outside.asked.load(Ordering::SeqCst) - before, 1 + 2);
}

/// A conflict on a path the caller may not read says that there is one, and names the others.
pub async fn a_conflict_names_no_path_the_caller_may_not_read<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let files = |content| [("open", content), ("secret", content)];
    repo.stage(&ada, &draft("seed"), &files("0\n")).await;
    repo.land(&ada, &draft("seed"), "seed").await.unwrap();
    repo.stage(&ada, &draft("late"), &files("late\n")).await;
    repo.stage(&ada, &draft("first"), &files("first\n")).await;
    repo.land(&ada, &draft("first"), "first").await.unwrap();
    let main = repo.main().await;
    let conflict = |path: &str| {
        (
            path.parse::<Path>().unwrap(),
            PathConflict::File(FileConflict::Lines),
        )
    };

    let hiding = Outside::over(&harness, Some("secret"));
    let service = over(&harness, harness.landings(), hiding);
    let refused = land_as(&service, &repo, &ada, "late", None).await;
    assert_eq!(
        refused,
        Err(LandError::UnreadableConflicts(BTreeMap::from([conflict(
            "open"
        )])))
    );

    // The control: who may read both is told both.
    let refused = land_as(&harness.source_control(), &repo, &ada, "late", None).await;
    assert_eq!(
        refused,
        Err(LandError::Conflicts(BTreeMap::from([
            conflict("open"),
            conflict("secret")
        ])))
    );
    assert_eq!(repo.main().await, main);
}

/// A landing whose answer is lost is looked up by its attempt: made, it is answered as it landed;
/// not made, it is made once; and where its fate stays unknown the caller is told the attempt to
/// ask again with.
pub async fn a_landing_whose_answer_is_lost_lands_once<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    for (name, path) in [("made", "a"), ("unmade", "b"), ("lost", "c")] {
        repo.stage(&ada, &draft(name), &[(path, "1\n")]).await;
    }
    let authorisation = harness.authorisation();

    let made = Arc::new(LosesTheFirstAnswer(harness.landings(), AtomicU32::new(0)));
    let service = over(&harness, made.clone(), authorisation.clone());
    let landed = land_as(&service, &repo, &ada, "made", None).await.unwrap();
    assert_eq!(landed.position, 1);
    assert_eq!(repo.main().await, Some(landed.changeset));
    assert_eq!(made.1.load(Ordering::SeqCst), 1);

    let broken = |_: &Recording| Err(LedgerError::Unknown("the connection broke".to_owned()));
    let unmade = Refusing::new(harness.landings(), 1, broken);
    let service = over(&harness, unmade.clone(), authorisation.clone());
    let landed = land_as(&service, &repo, &ada, "unmade", None)
        .await
        .unwrap();
    assert_eq!(landed.position, 2);
    assert_eq!(unmade.asked.load(Ordering::SeqCst), 2);

    let lost = Refusing::new(harness.landings(), u32::MAX, broken);
    let service = over(&harness, lost, authorisation.clone());
    let unknown = land_as(&service, &repo, &ada, "lost", Some(attempt(1))).await;
    assert_eq!(
        unknown,
        Err(LandError::Unknown {
            attempt: attempt(1)
        })
    );
    assert_eq!(moves(&repo).await.len(), 2);
}

/// A hold of the store that ended before the move is taken again once; ended again, the landing
/// answers so, and lands when it is asked again.
pub async fn a_hold_that_ended_is_taken_again_once<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("a"), &[("a", "1\n")]).await;
    repo.stage(&ada, &draft("b"), &[("b", "1\n")]).await;
    let ended = |_: &Recording| Ok(Outcome::Expired);
    let authorisation = harness.authorisation();

    let once = Refusing::new(harness.landings(), 1, ended);
    let service = over(&harness, once.clone(), authorisation.clone());
    land_as(&service, &repo, &ada, "a", None).await.unwrap();
    assert_eq!(once.asked.load(Ordering::SeqCst), 2);

    let twice = Refusing::new(harness.landings(), 2, ended);
    let service = over(&harness, twice.clone(), authorisation.clone());
    let main = repo.main().await;
    let expired = land_as(&service, &repo, &ada, "b", Some(attempt(1))).await;
    assert_eq!(expired, Err(LandError::Expired));
    assert_eq!(repo.main().await, main);
    let landed = land_as(&service, &repo, &ada, "b", Some(attempt(1)))
        .await
        .unwrap();
    assert_eq!(repo.main().await, Some(landed.changeset));
}

/// How a version came to be is recorded with it: sealed on `main` as it was, carried over what
/// landed since, or merged with it.
pub async fn a_version_records_how_it_was_made<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let lines = |first: &str, last: &str| format!("{first}\n2\n3\n4\n{last}\n");
    repo.stage(&ada, &draft("seed"), &[("f", &lines("1", "5"))])
        .await;
    repo.land(&ada, &draft("seed"), "seed").await.unwrap();
    repo.stage(&ada, &draft("one"), &[("f", &lines("one", "5"))])
        .await;
    repo.stage(&ada, &draft("two"), &[("g", "1\n")]).await;
    repo.stage(&ada, &draft("three"), &[("f", &lines("1", "five"))])
        .await;
    let landings = Between::new(harness.landings(), nothing(), nothing());
    let service = over(&harness, landings.clone(), harness.authorisation().clone());

    for name in ["one", "two", "three"] {
        land_as(&service, &repo, &ada, name, None).await.unwrap();
    }

    let made: Vec<_> = landings
        .recorded
        .lock()
        .unwrap()
        .iter()
        .map(|landing| landing.made.how.clone())
        .collect();
    assert_eq!(
        made,
        [How::Sealed.into(), How::Carried.into(), How::Merged.into()]
    );
    assert_eq!(
        repo.read("f").await.as_deref(),
        Some(lines("one", "five").as_str())
    );
}
