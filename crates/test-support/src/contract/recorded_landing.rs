//! Landing through source control with its record in the ledger (ADR 0115, "A landing" and
//! "Answers"; ADR 0128): what an attempt asked again answers, and what a landing rests on.

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::future::BoxFuture;

use crate::contract::landings::{Refusing, id};
use crate::contract::permissions::{add_member, grant, revoke};
use crate::contract::{Deployment, MAX_UPLOAD_SIZE, Repo, draft};
use adapter_memory::MemoryObjectStore;
use app::domain::ledger::changeset::Change;
use app::domain::ledger::merge::FileConflict;
use app::domain::organisation::principal::Caller;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::file::{File, FileKind};
use app::domain::store::path::Path;
use app::domain::workspaces::draft::{DraftId, Edit};
use app::port::driven::ledger::changeset_log::ChangesetLog as _;
use app::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, AuthorisationError, Decision, OUTSIDE_LIMIT, Resource,
};
use app::port::driven::organisation::membership::Access;
use app::port::driven::store::object_store::{
    Grant, Holder, ObjectStore, ObjectStoreError, Written,
};
use app::port::driven::workspaces::draft_store::DraftStore;
use app::port::driving::organisation::AccessError;
use app::port::driving::workspaces::source_control::{
    LandError, Landed, LandedWorkspace, Landing, PathConflict, ProposalError, SourceControl,
    SourceControlError,
};
use app::use_case::ledger::landing_attempts::LandingAttempts;
use app::use_case::workspaces::source_control::{SourceControlAdapters, SourceControlService};
use chunking::{Chunk, ChunkList, MAX_CHUNK};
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
/// `hidden`, that it takes its time over each path written, fails where told, and counts what it
/// was asked.
struct Outside {
    inner: Arc<dyn AuthorisationDecision>,
    hidden: Option<Path>,
    asked: AtomicU32,
    /// How many milliseconds it takes over a path written.
    slow: AtomicU32,
    /// The action it does not answer for.
    silent: Mutex<Option<Action>>,
    /// How many paths written it is deciding now, and the most it ever was.
    deciding: AtomicU32,
    most: AtomicU32,
    /// When it was asked about a path written, each time, since the epoch.
    written: Mutex<Vec<Duration>>,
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
        if *self.silent.lock().unwrap() == Some(action) {
            return Err(AuthorisationError::Backend("it is down".to_owned()));
        }
        if let (Action::Write, Resource::Path { .. }) = (action, resource) {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            self.written.lock().unwrap().push(now);
            let deciding = self.deciding.fetch_add(1, Ordering::SeqCst) + 1;
            self.most.fetch_max(deciding, Ordering::SeqCst);
            let slow = u64::from(self.slow.load(Ordering::SeqCst));
            tokio::time::sleep(Duration::from_millis(slow)).await;
            self.deciding.fetch_sub(1, Ordering::SeqCst);
        }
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
            slow: AtomicU32::new(0),
            silent: Mutex::new(None),
            deciding: AtomicU32::new(0),
            most: AtomicU32::new(0),
            written: Mutex::new(Vec::new()),
        })
    }
}

/// Source control over the harness's adapters, with `landings` and `authorisation` for its own.
fn over<H: Deployment>(
    harness: &H,
    landings: Arc<dyn Landings>,
    authorisation: Arc<dyn AuthorisationDecision>,
) -> SourceControlService {
    over_storing(harness, harness.objects().clone(), landings, authorisation)
}

/// The same, over `objects` too.
fn over_storing<H: Deployment>(
    harness: &H,
    objects: Arc<dyn ObjectStore>,
    landings: Arc<dyn Landings>,
    authorisation: Arc<dyn AuthorisationDecision>,
) -> SourceControlService {
    SourceControlService::new(
        SourceControlAdapters {
            objects,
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

/// Waits for `time`.
fn pause(time: Duration) -> BoxFuture<'static, ()> {
    Box::pin(tokio::time::sleep(time))
}

/// An object store that takes [`SlowObjects::EACH`] to give an object.
struct SlowObjects(Arc<MemoryObjectStore>);

impl SlowObjects {
    const EACH: Duration = Duration::from_millis(300);
}

#[async_trait::async_trait]
impl ObjectStore for SlowObjects {
    async fn put(
        &self,
        repository: RepositoryId,
        bytes: Vec<u8>,
    ) -> Result<Address, ObjectStoreError> {
        self.0.put(repository, bytes).await
    }

    async fn get(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<Vec<u8>, ObjectStoreError> {
        tokio::time::sleep(Self::EACH).await;
        self.0.get(repository, address).await
    }

    async fn size(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<u64, ObjectStoreError> {
        self.0.size(repository, address).await
    }

    async fn exists(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<bool, ObjectStoreError> {
        self.0.exists(repository, address).await
    }

    async fn download_grant(
        &self,
        repository: RepositoryId,
        address: Address,
        holder: Holder,
    ) -> Result<Grant, ObjectStoreError> {
        self.0.download_grant(repository, address, holder).await
    }

    async fn remove_batch(&self, repository: RepositoryId) -> Result<u64, ObjectStoreError> {
        self.0.remove_batch(repository).await
    }

    async fn written(
        &self,
        repository: RepositoryId,
        after: Option<Address>,
        limit: usize,
    ) -> Result<Vec<Written>, ObjectStoreError> {
        self.0.written(repository, after, limit).await
    }

    async fn remove(
        &self,
        repository: RepositoryId,
        addresses: &[Address],
    ) -> Result<(), ObjectStoreError> {
        self.0.remove(repository, addresses).await
    }
}

/// Records in `caller`'s draft `name` at `big` a chunked file of `chunks`, as if the `worker` had
/// named it.
async fn record_large<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    name: &str,
    chunks: [&str; 2],
) {
    let mut listed = Vec::new();
    for (chunk, length) in chunks.into_iter().zip([MAX_CHUNK, 1]) {
        let digest = *repo.upload(chunk).await.digest();
        listed.push(Chunk { length, digest });
    }
    let list = ChunkList::new(listed).unwrap().encode();
    let objects = repo.harness.objects();
    let file = File {
        chunked: true,
        kind: FileKind::Regular,
        content: objects.put(repo.id, list).await.unwrap(),
    };
    let id = DraftId {
        principal: caller.principal().id(),
        name: draft(name),
    };
    let drafts = repo.harness.drafts();
    let main = repo.main().await;
    let opened = drafts.open(repo.id, &id, main, None).await.unwrap();
    let edit = Edit::Record(Change::File(file));
    let edits = BTreeMap::from([("big".parse().unwrap(), edit)]);
    drafts
        .record(repo.id, &id, opened.instance, opened.version, edits)
        .await
        .unwrap();
}

/// A landing that changes a large file, whose old bytes and new take longer to read than an answer
/// is good for, lands: the outside is asked again once they are read, and not before.
pub async fn an_answer_does_not_age_while_large_files_are_read<H: Deployment>() {
    const LIMIT: Duration = Duration::from_millis(800);
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    record_large(&repo, &ada, "seed", ["old", "o"]).await;
    let plain = harness.source_control();
    land_as(&plain, &repo, &ada, "seed", None).await.unwrap();
    record_large(&repo, &ada, "work", ["new", "n"]).await;
    // The list and the two chunks of one file.
    assert!(SlowObjects::EACH * 3 > LIMIT);
    let outside = Outside::over(&harness, None);
    let objects = Arc::new(SlowObjects(harness.objects().clone()));
    let service = over_storing(&harness, objects, harness.landings(), outside.clone())
        .with_outside_limit(LIMIT, pause);

    let landed = land_as(&service, &repo, &ada, "work", None).await;

    assert_eq!(landed.map(|landed| landed.position), Ok(2));
    // Reading the repository, then writing and reading the path before the gate, and writing it
    // in the gate.
    assert_eq!(outside.asked.load(Ordering::SeqCst), 1 + 2 + 1);
}

/// An answer past half its limit is asked for again before the commit is written, so that it does
/// not grow too old meanwhile.
pub async fn an_answer_past_half_its_limit_is_asked_for_again<H: Deployment>() {
    // Reading the list twice and the two chunks takes 1.2 s: past the half, and not the whole.
    const LIMIT: Duration = Duration::from_millis(2200);
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    record_large(&repo, &ada, "work", ["new", "n"]).await;
    assert!(SlowObjects::EACH * 4 > LIMIT / 2);
    let outside = Outside::over(&harness, None);
    let objects = Arc::new(SlowObjects(harness.objects().clone()));
    let service = over_storing(&harness, objects, harness.landings(), outside.clone())
        .with_outside_limit(LIMIT, pause);

    land_as(&service, &repo, &ada, "work", None).await.unwrap();

    // As above: one for reading the repository, two before the gate and one in it.
    assert_eq!(outside.asked.load(Ordering::SeqCst), 1 + 2 + 1);
}

/// One answer that does not come ends the landing at the limit, though it is the only one asked
/// for.
pub async fn one_slow_answer_ends_the_landing_at_the_limit<H: Deployment>() {
    const LIMIT: Duration = Duration::from_millis(300);
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("work"), &[("a", "1\n")]).await;
    let outside = Outside::over(&harness, None);
    outside.slow.store(60_000, Ordering::SeqCst);
    let service =
        over(&harness, harness.landings(), outside.clone()).with_outside_limit(LIMIT, pause);

    let landing = land_as(&service, &repo, &ada, "work", None);
    let refused = tokio::time::timeout(Duration::from_secs(20), landing).await;

    assert_eq!(refused, Ok(Err(LandError::AnswersTooOld)));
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
    let held = harness
        .source_control()
        .workspace(&ada, repo.id, &work)
        .await
        .unwrap();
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
    // One stage before it landed; the change's version and the workspace's are not one number.
    let opened = LandedWorkspace {
        instance: held.instance.get(),
        version: 1,
    };
    assert_eq!(landed.workspace, Some(opened));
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
    let later = LandedWorkspace {
        version: 2,
        ..opened
    };
    assert_eq!((rest.version, rest.workspace), (1, Some(later)));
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

    // A file put as `main` has it already changes nothing either.
    repo.stage(&ada, &work, &[("a", "a1\n")]).await;
    let same = land_as(&service, &repo, &ada, "work", Some(attempt(2))).await;
    assert_eq!(same, Err(LandError::NothingChanged));

    // The control: beside one that differs it lands, and only that one is changed.
    repo.stage(&ada, &work, &[("b", "b1\n")]).await;
    let beside = land_as(&service, &repo, &ada, "work", Some(attempt(2))).await;
    let beside = beside.unwrap();
    assert_eq!(beside.position, 2);
    let changeset = harness.log().get(repo.id, beside.changeset).await.unwrap();
    let changed: Vec<String> = changeset.changes.keys().map(ToString::to_string).collect();
    assert_eq!(changed, ["b"]);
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
    stage_all(&repo, &ada, "more", &many(17)).await;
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

    // The ledger finds an answer too old once, so the oldest, those of the paths asked about
    // first and together, are asked for again, and no other is.
    let before = outside.asked.load(Ordering::SeqCst);
    let old = Refusing::new(harness.landings(), 1, |_| {
        Ok(Outcome::Changed(Changed::Permissions))
    });
    let service = over(&harness, old.clone(), outside.clone());
    land_as(&service, &repo, &ada, "more", None).await.unwrap();
    assert_eq!(old.asked.load(Ordering::SeqCst), 2);
    // Reading the repository, then writing and reading the 17 paths, then writing 16 of them.
    assert_eq!(
        outside.asked.load(Ordering::SeqCst) - before,
        1 + 17 + 17 + 16
    );
}

/// A question is told in the database's time as asked when it was, and no later, whether it was
/// asked before the landing read what it is judged on or after; how long the outside took over it
/// makes the answer no older than that.
pub async fn an_answer_is_as_old_as_its_question<H: Deployment>() {
    const SLOW: u32 = 700;
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("work"), &[("a", "1\n")]).await;
    let outside = Outside::over(&harness, None);
    outside.slow.store(SLOW, Ordering::SeqCst);
    // The ledger refuses the first move for the answer's age, so it is asked for again.
    let old = Refusing::new(harness.landings(), 1, |_| {
        Ok(Outcome::Changed(Changed::Permissions))
    });
    let landings = Between::new(old, nothing(), nothing());
    let service = over(&harness, landings.clone(), outside.clone());

    land_as(&service, &repo, &ada, "work", None).await.unwrap();

    let recorded = landings.recorded.lock().unwrap().clone();
    let asked = outside.written.lock().unwrap().clone();
    assert_eq!(asked.len(), 2);
    assert_eq!(recorded.len(), 2);
    for (recording, asked) in recorded.iter().zip(asked) {
        let Permissions::Questions(questions) = &recording.used.permissions else {
            panic!("{:?}", recording.used);
        };
        let told = questions.first().unwrap().asked_at.unix_micros();
        let asked = i64::try_from(asked.as_micros()).unwrap();
        assert!(told <= asked, "{told} is after {asked}");
        assert!(
            asked - told < i64::from(SLOW) * 1000 / 2,
            "{told} is long before {asked}"
        );
    }
}

/// The names and contents of `count` files.
fn many(count: usize) -> Vec<(String, String)> {
    (0..count)
        .map(|n| (format!("f{n:03}"), "1\n".to_owned()))
        .collect()
}

/// Stages `files` in `caller`'s draft `name`.
async fn stage_all<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    name: &str,
    files: &[(String, String)],
) {
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, content)| (path.as_str(), content.as_str()))
        .collect();
    repo.stage(caller, &draft(name), &files).await;
}

/// A landing whose paths would take the outside longer than its answers are good for one after
/// another lands, since they are asked about side by side, and never about more than a few at once.
pub async fn many_paths_are_asked_about_side_by_side<H: Deployment>() {
    const PATHS: usize = 256;
    const SLOW: u32 = 50;
    const LIMIT: Duration = Duration::from_secs(12);
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    stage_all(&repo, &ada, "work", &many(PATHS)).await;
    let outside = Outside::over(&harness, None);
    outside.slow.store(SLOW, Ordering::SeqCst);
    let service =
        over(&harness, harness.landings(), outside.clone()).with_outside_limit(LIMIT, pause);
    assert!(Duration::from_millis(u64::from(SLOW)) * u32::try_from(PATHS).unwrap() > LIMIT);

    let landed = land_as(&service, &repo, &ada, "work", None).await;

    assert_eq!(landed.map(|landed| landed.position), Ok(1));
    let most = outside.most.load(Ordering::SeqCst);
    assert!((2..=8).contains(&most), "{most}");
    // Each path is asked to write and to read, and a write answer grown old once more.
    let asked = outside.asked.load(Ordering::SeqCst);
    let paths = u32::try_from(PATHS).unwrap();
    assert!((1 + 2 * paths..=1 + 3 * paths).contains(&asked), "{asked}");
}

/// Where the outside does not answer for every path within the limit the landing is refused within
/// one round of asking, before the gate and in it; what waits for the gate then lands, and has not
/// waited for a second round.
pub async fn an_outside_too_slow_for_its_limit_refuses_within_one_round<H: Deployment>() {
    const PATHS: usize = 256;
    const SLOW: u32 = 50;
    const LIMIT: Duration = Duration::from_millis(1000);
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    stage_all(&repo, &ada, "work", &many(PATHS)).await;
    repo.stage(&ada, &draft("other"), &[("other", "1\n")]).await;
    let round = Duration::from_millis(u64::from(SLOW)) * u32::try_from(PATHS).unwrap() / 8;
    assert!(round > LIMIT);
    let paths = u32::try_from(PATHS).unwrap();

    let outside = Outside::over(&harness, None);
    outside.slow.store(SLOW, Ordering::SeqCst);
    let service =
        over(&harness, harness.landings(), outside.clone()).with_outside_limit(LIMIT, pause);
    // Longer than either part takes, so that a landing that asks for ever fails the test.
    let ends = round * 8;
    let landing = land_as(&service, &repo, &ada, "work", None);
    let refused = tokio::time::timeout(ends, landing).await.unwrap();
    assert_eq!(refused, Err(LandError::AnswersTooOld));
    let asked = outside.asked.load(Ordering::SeqCst);
    assert!(asked <= 1 + 2 * paths, "{asked}");

    // The outside is quick before the gate. As `main` is moved the answers have grown too old, and
    // it is slow from then on.
    let outside = Outside::over(&harness, None);
    let slowed: Arc<Mutex<Option<Instant>>> = Arc::default();
    let slowing = {
        let (outside, slowed) = (outside.clone(), Arc::clone(&slowed));
        Box::new(move |asked| -> BoxFuture<'static, ()> {
            let (outside, slowed) = (outside.clone(), Arc::clone(&slowed));
            Box::pin(async move {
                if asked == 0 {
                    tokio::time::sleep(LIMIT).await;
                    outside.slow.store(SLOW, Ordering::SeqCst);
                    *slowed.lock().unwrap() = Some(Instant::now());
                }
            })
        })
    };
    let landings = Between::new(harness.landings(), slowing, nothing());
    let service =
        over(&harness, landings.clone(), outside.clone()).with_outside_limit(LIMIT, pause);
    let slow = land_as(&service, &repo, &ada, "work", None);
    let other = async {
        // Once the other landing holds the gate.
        while landings.asked.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let landed = land_as(&service, &repo, &ada, "other", None).await;
        (landed, slowed.lock().unwrap().unwrap().elapsed())
    };
    let both = futures_util::future::join(slow, other);
    let (refused, (landed, waited)) = tokio::time::timeout(ends, both).await.unwrap();
    assert_eq!(refused, Err(LandError::AnswersTooOld));
    assert_eq!(landed.map(|landed| landed.position), Ok(1));
    assert!(waited < round * 2, "{waited:?}");
    let asked = outside.asked.load(Ordering::SeqCst);
    // Each path written and read before the gate and written once in it, one for reading the
    // repository, and the other landing's own.
    assert!(asked <= 1 + 3 * paths + 4, "{asked}");
}

/// An attempt asked again of an outside that does not answer for who may read the repository may
/// have landed, so its outcome is not known; one asked for the first time has not.
pub async fn an_attempt_nobody_can_judge_is_not_known<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("work"), &[("a", "1\n")]).await;
    repo.stage(&ada, &draft("more"), &[("b", "1\n")]).await;
    let outside = Outside::over(&harness, None);
    let service = over(&harness, harness.landings(), outside.clone());
    let landed = land_as(&service, &repo, &ada, "work", Some(attempt(1)))
        .await
        .unwrap();
    let landing = || Landing {
        message: String::new(),
        timestamp: 0,
    };
    let down = AccessError::Authorisation(AuthorisationError::Backend("it is down".to_owned()));

    *outside.silent.lock().unwrap() = Some(Action::Read);
    let unknown = land_as(&service, &repo, &ada, "work", Some(attempt(1))).await;
    assert_eq!(
        unknown,
        Err(LandError::Unknown {
            attempt: attempt(1)
        })
    );
    // The control: without an attempt nothing can have landed.
    let refused = service
        .land(&ada, repo.id, &draft("more"), landing(), None)
        .await;
    assert_eq!(refused, Err(SourceControlError::Access(down.clone())));

    // Who may read the repository is told what the ledger has of the attempt.
    *outside.silent.lock().unwrap() = Some(Action::Write);
    let again = land_as(&service, &repo, &ada, "work", Some(attempt(1))).await;
    assert_eq!(again, Ok(landed));
    let refused = land_as(&service, &repo, &ada, "more", Some(attempt(2))).await;
    assert_eq!(refused, Err(LandError::Access(down)));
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

/// A proposal whose file is under a file its proposer may not read says that there is one, and does
/// not name it.
pub async fn a_proposals_conflict_names_no_path_the_caller_may_not_read<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("seed"), &[("secret", "1\n")]).await;
    repo.land(&ada, &draft("seed"), "seed").await.unwrap();
    repo.stage(&ada, &draft("under"), &[("secret/below", "1\n")])
        .await;
    let propose = async |service: SourceControlService| {
        let landing = Landing {
            message: "m".to_owned(),
            timestamp: 0,
        };
        let name = "p".parse().unwrap();
        service
            .put_proposal_ref(&ada, repo.id, &name, &draft("under"), None, landing)
            .await
    };

    let hiding = Outside::over(&harness, Some("secret"));
    let refused = propose(over(&harness, harness.landings(), hiding)).await;
    assert_eq!(
        refused,
        Err(SourceControlError::Proposal(ProposalError::Changeset(
            LandError::UnreadableConflicts(BTreeMap::new())
        )))
    );

    // The control: who may read the file is told which it is.
    let refused = propose(harness.source_control()).await;
    let conflict = (
        "secret".parse().unwrap(),
        PathConflict::FileAgainstDirectory,
    );
    assert_eq!(
        refused,
        Err(SourceControlError::Proposal(ProposalError::Changeset(
            LandError::Conflicts(BTreeMap::from([conflict]))
        )))
    );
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
