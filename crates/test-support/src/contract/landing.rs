//! Landing drafts on `main` through the in-memory adapters.

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use futures_util::future::join;
use tokio::sync::Notify;
use tokio::time::timeout;

use crate::contract::{Deployment, MAX_UPLOAD_SIZE, Repo, draft, scoped_bot};
use app::domain::ledger::changeset::{Change as StagedChange, Changeset};
use app::domain::ledger::merge::FileConflict;
use app::domain::ledger::proposal::ProposalName;
use app::domain::organisation::name::DraftName;
use app::domain::organisation::principal::Caller;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::path::{Path, Prefix};
use app::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use app::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, AuthorisationError, Decision, Resource,
};
use app::port::driving::checks::Checks;
use app::port::driving::organisation::AccessError;
use app::port::driving::workspaces::source_control::{LandError, Landing, PathConflict};
use app::port::driving::workspaces::source_control::{SourceControl, SourceControlError};
use app::use_case::ledger::landing_attempts::LandingAttempts;
use app::use_case::workspaces::source_control::{
    AfterLanding, AfterLandingError, SourceControlAdapters, SourceControlService,
};
use ledger::domain::digest::CommitName;
use ledger::domain::field::Count;
use ledger::domain::landing::{Grounds, Landing as Recording};
use ledger::port::driven::landings::{Asked, Landings, Outcome};
use ledger::port::driven::ledger::{Attempt, LedgerError};

/// Lands a first changeset writing `files` and checks that `main` points at it.
async fn seed<H: Deployment>(repo: &Repo<'_, H>, ada: &Caller, files: &[(&str, &str)]) -> Address {
    let draft = draft("seed");
    repo.stage(ada, &draft, files).await;
    let seed = repo.land(ada, &draft, "seed").await.unwrap();
    assert_eq!(repo.main().await, Some(seed));
    for (path, content) in files {
        assert_eq!(repo.read(path).await.as_deref(), Some(*content));
    }
    seed
}

/// Drafts changing disjoint paths from one base both land.
pub async fn drafts_changing_disjoint_paths_from_one_base_both_land<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    seed(&repo, &ada, &[("a", "a0\n"), ("b", "b0\n")]).await;
    let (left, right) = (draft("left"), draft("right"));
    repo.stage(&ada, &left, &[("a", "a1\n")]).await;
    repo.stage(&ada, &right, &[("b", "b1\n")]).await;

    let first = repo.land(&ada, &left, "left").await.unwrap();
    let second = repo.land(&ada, &right, "right").await.unwrap();

    assert_eq!(repo.main().await, Some(second));
    assert_eq!(
        harness.log().get(repo.id, second).await.unwrap().parents,
        [first]
    );
    assert_eq!(repo.read("a").await.as_deref(), Some("a1\n"));
    assert_eq!(repo.read("b").await.as_deref(), Some("b1\n"));
}

/// A bot whose token's scope names `codehub:repo.read` alone lands no draft, one that changes no
/// path included, and snapshots nothing into one, and `main` and the draft stay as they were; its
/// owner snapshots into the same draft, and lands it once it changes something (ADR 0102).
pub async fn a_bot_whose_scope_names_no_write_lands_no_draft_that_changes_nothing<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let seeded = seed(&repo, &ada, &[("a", "a0\n")]).await;
    let empty = draft("empty");
    let source_control = harness.source_control();
    source_control
        .open_workspace(&ada, repo.id, &empty)
        .await
        .unwrap();
    let reader = scoped_bot(&ada, "codehub:repo.read");
    let denied = AccessError::Denied(Action::Write);

    let snapshot = source_control
        .snapshot(&reader, repo.id, &empty, BTreeMap::new(), Vec::new())
        .await;
    assert_eq!(snapshot, Err(SourceControlError::Access(denied.clone())));
    let landed = repo.land(&reader, &empty, "bot").await;
    assert_eq!(
        landed,
        Err(SourceControlError::Land(LandError::Access(denied)))
    );
    assert_eq!(repo.main().await, Some(seeded));
    source_control
        .workspace(&ada, repo.id, &empty)
        .await
        .unwrap();

    // The control: the owner snapshots into the same draft, which is refused for changing nothing
    // alone.
    source_control
        .snapshot(&ada, repo.id, &empty, BTreeMap::new(), Vec::new())
        .await
        .unwrap();
    assert_eq!(
        repo.land(&ada, &empty, "owner").await,
        Err(SourceControlError::Land(LandError::NothingChanged))
    );
    repo.stage(&ada, &empty, &[("b", "b0\n")]).await;
    let landed = repo.land(&ada, &empty, "owner").await.unwrap();
    assert_eq!(repo.main().await, Some(landed));
}

/// Drafts changing different lines of one file all land.
pub async fn drafts_changing_different_lines_of_one_file_all_land<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    seed(&repo, &ada, &[("f", "1\n2\n3\n4\n5\n")]).await;
    let left = draft("left");
    let middle = draft("middle");
    let right = draft("right");
    repo.stage(&ada, &left, &[("f", "one\n2\n3\n4\n5\n")]).await;
    repo.stage(&ada, &middle, &[("f", "1\n2\nthree\n4\n5\n")])
        .await;
    repo.stage(&ada, &right, &[("f", "1\n2\n3\n4\nfive\n")])
        .await;

    repo.land(&ada, &left, "left").await.unwrap();
    repo.land(&ada, &middle, "middle").await.unwrap();
    // The last merges against both earlier landings at once.
    let last = repo.land(&ada, &right, "right").await.unwrap();

    assert_eq!(repo.main().await, Some(last));
    assert_eq!(
        repo.read("f").await.as_deref(),
        Some("one\n2\nthree\n4\nfive\n")
    );
}

/// A draft changing the same lines differently is rejected naming the path.
pub async fn a_draft_changing_the_same_lines_differently_is_rejected_naming_the_path<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    seed(&repo, &ada, &[("f", "1\n2\n3\n"), ("g", "g\n")]).await;
    let first = draft("first");
    let other_line = draft("other-line");
    let same_line = draft("same-line");
    repo.stage(&ada, &first, &[("f", "1\ntwo\n3\n")]).await;
    repo.stage(&ada, &other_line, &[("f", "one\n2\n3\n")]).await;
    repo.stage(
        &ada,
        &same_line,
        &[("f", "1\ndeux\n3\n"), ("g", "changed\n")],
    )
    .await;
    repo.land(&ada, &first, "first").await.unwrap();

    // Control: a draft from the same base changing another line of the file lands.
    let landed = repo.land(&ada, &other_line, "other line").await.unwrap();
    assert_eq!(repo.read("f").await.as_deref(), Some("one\ntwo\n3\n"));

    assert_eq!(
        repo.land(&ada, &same_line, "same line").await,
        Err(SourceControlError::Land(LandError::Conflicts(
            BTreeMap::from([(
                "f".parse().unwrap(),
                PathConflict::File(FileConflict::Lines)
            )])
        )))
    );
    assert_eq!(repo.main().await, Some(landed));
    assert_eq!(repo.read("f").await.as_deref(), Some("one\ntwo\n3\n"));
    assert_eq!(repo.read("g").await.as_deref(), Some("g\n"));
}

/// A file where main made a directory is rejected naming the file.
pub async fn a_file_where_main_made_a_directory_is_rejected_naming_the_file<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let base = seed(&repo, &ada, &[("x", "x\n")]).await;
    let (directory, file) = (draft("directory"), draft("file"));
    repo.stage(&ada, &directory, &[("d/e", "e\n")]).await;
    repo.stage(&ada, &file, &[("d", "d\n")]).await;
    repo.land(&ada, &directory, "directory").await.unwrap();

    // Control: the same draft lands where `main` has no directory at its path.
    let control_harness = H::start().await;
    let control_ada = control_harness.caller("ada").await;
    let control = control_harness.repository(&control_ada, "acme").await;
    assert_eq!(seed(&control, &control_ada, &[("x", "x\n")]).await, base);
    control.stage(&control_ada, &file, &[("d", "d\n")]).await;
    assert!(control.land(&control_ada, &file, "file").await.is_ok());

    let main = repo.main().await;
    assert_eq!(
        repo.land(&ada, &file, "file").await,
        Err(SourceControlError::Land(LandError::Conflicts(
            BTreeMap::from([("d".parse().unwrap(), PathConflict::FileAgainstDirectory)])
        )))
    );
    assert_eq!(repo.main().await, main);
}

/// Landings that, at each move of `main` they are asked for, first land the next of `rivals`, so
/// `main` moves between a landing's read of it and its own move. Once the rivals are spent they
/// pass the move through. They count the moves asked.
struct RivalsLandFirst {
    inner: Arc<dyn Landings>,
    source_control: SourceControlService,
    repository: RepositoryId,
    rivals: Vec<DraftName>,
    caller: Caller,
    asked: AtomicU32,
}

#[async_trait::async_trait]
impl Landings for RivalsLandFirst {
    async fn grounds(&self, asked: &Asked) -> Result<Grounds, LedgerError> {
        self.inner.grounds(asked).await
    }

    async fn land(&self, attempt: Attempt, landing: &Recording) -> Result<Outcome, LedgerError> {
        let asked = self.asked.fetch_add(1, Ordering::SeqCst);
        if let Some(rival) = usize::try_from(asked)
            .ok()
            .and_then(|index| self.rivals.get(index))
        {
            let landing = Landing {
                message: "rival".to_owned(),
                timestamp: 0,
            };
            self.source_control
                .land(&self.caller, self.repository, rival, landing, None)
                .await
                .unwrap();
        }
        self.inner.land(attempt, landing).await
    }

    async fn arrived_at(
        &self,
        repository: Count,
        commit: &CommitName,
    ) -> Result<Option<Count>, LedgerError> {
        self.inner.arrived_at(repository, commit).await
    }
}

/// An authorisation decision that counts the decisions asked of the one it wraps.
struct CountsDecisions {
    inner: Arc<dyn AuthorisationDecision>,
    asked: AtomicU32,
}

#[async_trait::async_trait]
impl AuthorisationDecision for CountsDecisions {
    async fn decide(
        &self,
        subject: &Caller,
        action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.inner.decide(subject, action, resource).await
    }
}

/// `caller` landing `draft` through source control over `landings` and `authorisation`, trying at most
/// `attempts` times.
async fn land_through<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    draft: &DraftName,
    landings: &Arc<RivalsLandFirst>,
    authorisation: &Arc<CountsDecisions>,
    attempts: u32,
) -> Result<Address, SourceControlError> {
    let harness = repo.harness;
    SourceControlService::new(
        SourceControlAdapters {
            objects: harness.objects().clone(),
            incoming: harness.objects().clone(),
            holds: harness.holds().clone(),
            log: harness.log().clone(),
            derived: harness.derived().clone(),
            commits: harness.commits().clone(),
            landings: landings.clone(),
            drafts: harness.drafts().clone(),
            cache_refs: harness.cache_refs().clone(),
            queue: harness.queue().clone(),
            releases: harness.releases().clone(),
            directory: harness.directory().clone(),
            authorisation: authorisation.clone(),
            definitions: harness.definitions().clone(),
        },
        MAX_UPLOAD_SIZE,
    )
    .with_landing_attempts(LandingAttempts::new(NonZeroU32::new(attempts).unwrap()))
    .land(
        caller,
        repo.id,
        draft,
        Landing {
            message: draft.to_string(),
            timestamp: 0,
        },
        None,
    )
    .await
    .map(|landed| landed.changeset)
}

/// A double that lets `rivals` land first, one at each compare-and-swap.
fn racing<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    rivals: &[&DraftName],
) -> Arc<RivalsLandFirst> {
    Arc::new(RivalsLandFirst {
        inner: repo.harness.landings(),
        source_control: repo.harness.source_control(),
        repository: repo.id,
        rivals: rivals.iter().map(|rival| (*rival).clone()).collect(),
        caller: caller.clone(),
        asked: AtomicU32::new(0),
    })
}

/// A counter over `harness`'s authorisation decision.
fn counting<H: Deployment>(harness: &H) -> Arc<CountsDecisions> {
    Arc::new(CountsDecisions {
        inner: harness.authorisation().clone(),
        asked: AtomicU32::new(0),
    })
}

/// Stages `count` rival drafts, each writing a path of its own, and returns their names.
async fn stage_rivals<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    count: usize,
) -> Vec<DraftName> {
    let rivals: Vec<DraftName> = (0..count).map(|n| draft(&format!("rival-{n}"))).collect();
    for (n, rival) in rivals.iter().enumerate() {
        repo.stage(caller, rival, &[(&format!("b{n}"), "b\n")])
            .await;
    }
    rivals
}

/// A landing that loses the compare and swap at every attempt is not applied.
pub async fn a_landing_that_loses_the_compare_and_swap_is_not_applied<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let base = seed(&repo, &ada, &[("a", "a0\n")]).await;
    let late = draft("late");
    repo.stage(&ada, &late, &[("a", "a1\n")]).await;
    let rivals = stage_rivals(&repo, &ada, 5).await;
    let spent = racing(&repo, &ada, &rivals.iter().take(3).collect::<Vec<_>>());
    let one_short = racing(&repo, &ada, &rivals.iter().skip(3).collect::<Vec<_>>());
    let decisions = counting(&harness);

    let lost = land_through(&repo, &ada, &late, &spent, &decisions, 3).await;

    let main = repo.main().await;
    assert_ne!(main, Some(base));
    assert_eq!(
        lost,
        Err(SourceControlError::Land(LandError::MainMoved {
            current: main
        }))
    );
    assert_eq!(spent.asked.load(Ordering::SeqCst), 3);
    assert_eq!(repo.read("a").await.as_deref(), Some("a0\n"));
    assert_eq!(repo.read("b2").await.as_deref(), Some("b\n"));

    // Control: with one swap fewer lost than the bound allows, the same draft lands.
    let landed = land_through(&repo, &ada, &late, &one_short, &decisions, 3)
        .await
        .unwrap();
    assert_eq!(one_short.asked.load(Ordering::SeqCst), 3);
    assert_eq!(repo.main().await, Some(landed));
    assert_eq!(repo.read("a").await.as_deref(), Some("a1\n"));
}

/// A landing that loses the compare and swap is tried again by the server.
pub async fn a_landing_that_loses_the_compare_and_swap_is_tried_again_by_the_server<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    seed(&repo, &ada, &[("a", "a0\n")]).await;
    let late = draft("late");
    repo.stage(&ada, &late, &[("a", "a1\n")]).await;
    let rivals = stage_rivals(&repo, &ada, 3).await;
    let losing = racing(&repo, &ada, &rivals.iter().collect::<Vec<_>>());
    let decisions = counting(&harness);

    let landed = land_through(&repo, &ada, &late, &losing, &decisions, 5)
        .await
        .unwrap();

    assert_eq!(losing.asked.load(Ordering::SeqCst), 4);
    assert_eq!(repo.main().await, Some(landed));
    for path in ["b0", "b1", "b2"] {
        assert_eq!(repo.read(path).await.as_deref(), Some("b\n"), "{path}");
    }
    assert_eq!(repo.read("a").await.as_deref(), Some("a1\n"));
}

/// The authorisation of a landing is asked once, however often the swap is lost.
pub async fn the_authorisation_of_a_landing_is_asked_once_however_often_the_swap_is_lost<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    seed(&repo, &ada, &[("a", "a0\n"), ("c", "c0\n")]).await;
    let (quiet, late) = (draft("quiet"), draft("late"));
    repo.stage(&ada, &quiet, &[("c", "c1\n")]).await;
    repo.stage(&ada, &late, &[("a", "a1\n")]).await;
    let rivals = stage_rivals(&repo, &ada, 3).await;
    // Control: a landing that loses no swap asks at least one decision.
    let alone = counting(&harness);
    land_through(&repo, &ada, &quiet, &racing(&repo, &ada, &[]), &alone, 5)
        .await
        .unwrap();
    let once = alone.asked.load(Ordering::SeqCst);
    assert!(once > 0);

    let losing = racing(&repo, &ada, &rivals.iter().collect::<Vec<_>>());
    let decisions = counting(&harness);
    land_through(&repo, &ada, &late, &losing, &decisions, 5)
        .await
        .unwrap();

    assert_eq!(losing.asked.load(Ordering::SeqCst), 4);
    assert_eq!(decisions.asked.load(Ordering::SeqCst), once);
}

/// A conflict that appears on a retry is answered as a conflict naming the path.
pub async fn a_conflict_that_appears_on_a_retry_is_answered_naming_the_path<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    seed(&repo, &ada, &[("f", "1\n2\n3\n4\n5\n")]).await;
    let (late, same, control, other) = (
        draft("late"),
        draft("same-line"),
        draft("control"),
        draft("other-line"),
    );
    repo.stage(&ada, &late, &[("f", "one\n2\n3\n4\n5\n")]).await;
    repo.stage(&ada, &same, &[("f", "uno\n2\n3\n4\n5\n")]).await;
    repo.stage(&ada, &control, &[("f", "1\n2\nthree\n4\n5\n")])
        .await;
    repo.stage(&ada, &other, &[("f", "1\n2\n3\n4\nfive\n")])
        .await;
    let decisions = counting(&harness);

    // The first attempt loses to a landing on the same line; the retry finds the conflict.
    let conflicting = racing(&repo, &ada, &[&same]);
    let lost = land_through(&repo, &ada, &late, &conflicting, &decisions, 5).await;

    assert_eq!(
        lost,
        Err(SourceControlError::Land(LandError::Conflicts(
            BTreeMap::from([(
                "f".parse().unwrap(),
                PathConflict::File(FileConflict::Lines)
            )])
        )))
    );
    assert_eq!(conflicting.asked.load(Ordering::SeqCst), 1);
    assert_eq!(repo.read("f").await.as_deref(), Some("uno\n2\n3\n4\n5\n"));

    // Control: losing the swap to a landing on another line is merged on the retry.
    let merging = racing(&repo, &ada, &[&other]);
    land_through(&repo, &ada, &control, &merging, &decisions, 5)
        .await
        .unwrap();
    assert_eq!(merging.asked.load(Ordering::SeqCst), 2);
    assert_eq!(
        repo.read("f").await.as_deref(),
        Some("uno\n2\nthree\n4\nfive\n")
    );
}

/// How long the first landing waits for a second to read `main`.
const OVERLAP_WAIT: Duration = Duration::from_secs(1);

/// Landings that hold the first between its read of `main` and its move until a second has read
/// `main` too, or `OVERLAP_WAIT` has passed. They count the landings in that window, and the most
/// there were at once.
struct CountsLandingsInFlight {
    inner: Arc<dyn Landings>,
    in_flight: AtomicU32,
    most: AtomicU32,
    held: AtomicBool,
}

#[async_trait::async_trait]
impl Landings for CountsLandingsInFlight {
    async fn grounds(&self, asked: &Asked) -> Result<Grounds, LedgerError> {
        let grounds = self.inner.grounds(asked).await?;
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(now, Ordering::SeqCst);
        Ok(grounds)
    }

    async fn land(&self, attempt: Attempt, landing: &Recording) -> Result<Outcome, LedgerError> {
        if !self.held.swap(true, Ordering::SeqCst) {
            let start = Instant::now();
            while self.most.load(Ordering::SeqCst) < 2 && start.elapsed() < OVERLAP_WAIT {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        let landed = self.inner.land(attempt, landing).await;
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        landed
    }

    async fn arrived_at(
        &self,
        repository: Count,
        commit: &CommitName,
    ) -> Result<Option<Count>, LedgerError> {
        self.inner.arrived_at(repository, commit).await
    }
}

/// Lands the draft of each of `landings` at once through one source control, and returns the most
/// landings that were between their read of `main` and their compare-and-swap at once.
async fn most_landing_at_once<H: Deployment>(
    harness: &H,
    caller: &Caller,
    landings: [(RepositoryId, &DraftName); 2],
) -> u32 {
    let counted = Arc::new(CountsLandingsInFlight {
        inner: harness.landings(),
        in_flight: AtomicU32::new(0),
        most: AtomicU32::new(0),
        held: AtomicBool::new(false),
    });
    let service = SourceControlService::new(
        SourceControlAdapters {
            objects: harness.objects().clone(),
            incoming: harness.objects().clone(),
            holds: harness.holds().clone(),
            log: harness.log().clone(),
            derived: harness.derived().clone(),
            commits: harness.commits().clone(),
            landings: counted.clone(),
            drafts: harness.drafts().clone(),
            cache_refs: harness.cache_refs().clone(),
            queue: harness.queue().clone(),
            releases: harness.releases().clone(),
            directory: harness.directory().clone(),
            authorisation: harness.authorisation().clone(),
            definitions: harness.definitions().clone(),
        },
        MAX_UPLOAD_SIZE,
    );
    let [(first, first_draft), (second, second_draft)] = landings;
    let landing = |draft: &DraftName| Landing {
        message: draft.to_string(),
        timestamp: 0,
    };
    let (one, other) = join(
        service.land(caller, first, first_draft, landing(first_draft), None),
        service.land(caller, second, second_draft, landing(second_draft), None),
    )
    .await;
    one.unwrap();
    other.unwrap();
    counted.most.load(Ordering::SeqCst)
}

/// Two landings on one repository at once do not rebase and swap together.
pub async fn two_landings_on_one_repository_at_once_do_not_rebase_and_swap_together<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let other = harness.repository(&ada, "beta").await;
    let (left, right, third) = (draft("left"), draft("right"), draft("third"));
    repo.stage(&ada, &left, &[("a", "a1\n")]).await;
    repo.stage(&ada, &right, &[("b", "b1\n")]).await;
    repo.stage(&ada, &third, &[("c", "c1\n")]).await;
    other.stage(&ada, &left, &[("a", "a1\n")]).await;

    // Control: landings on two repositories do overlap, so the count can see an overlap.
    let apart = most_landing_at_once(&harness, &ada, [(repo.id, &left), (other.id, &left)]).await;
    let same = most_landing_at_once(&harness, &ada, [(repo.id, &right), (repo.id, &third)]).await;

    assert_eq!(apart, 2);
    assert_eq!(same, 1);
    assert_eq!(repo.read("b").await.as_deref(), Some("b1\n"));
    assert_eq!(repo.read("c").await.as_deref(), Some("c1\n"));
}

/// Source control over `harness`'s adapters, its changeset log replaced by `log`.
fn service_over<H: Deployment>(harness: &H, log: Arc<dyn ChangesetLog>) -> SourceControlService {
    SourceControlService::new(
        SourceControlAdapters {
            objects: harness.objects().clone(),
            incoming: harness.objects().clone(),
            holds: harness.holds().clone(),
            log,
            derived: harness.derived().clone(),
            commits: harness.commits().clone(),
            landings: harness.landings(),
            drafts: harness.drafts().clone(),
            cache_refs: harness.cache_refs().clone(),
            queue: harness.queue().clone(),
            releases: harness.releases().clone(),
            directory: harness.directory().clone(),
            authorisation: harness.authorisation().clone(),
            definitions: harness.definitions().clone(),
        },
        MAX_UPLOAD_SIZE,
    )
}

/// How long a step that must not wait on another landing may take.
const STEP_BOUND: Duration = Duration::from_secs(30);

/// Runs after each landing; the first does not finish until it is released.
struct BlocksFirstAfterLanding {
    blocked: AtomicBool,
    entered: Notify,
    release: Notify,
}

impl AfterLanding for BlocksFirstAfterLanding {
    async fn after_landing(
        &self,
        _repository: RepositoryId,
        _landed: Address,
        _timestamp: i64,
    ) -> Result<(), AfterLandingError> {
        if !self.blocked.swap(true, Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        Ok(())
    }
}

/// A landing waiting at the gate is not held behind another landing's `after_landing`.
pub async fn a_landing_waiting_at_the_gate_is_not_held_behind_anothers_after_landing<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let (left, right) = (draft("left"), draft("right"));
    repo.stage(&ada, &left, &[("a", "a1\n")]).await;
    repo.stage(&ada, &right, &[("b", "b1\n")]).await;
    let after = Arc::new(BlocksFirstAfterLanding {
        blocked: AtomicBool::new(false),
        entered: Notify::new(),
        release: Notify::new(),
    });
    let service =
        Arc::new(service_over(&harness, harness.log().clone()).with_after_landing(after.clone()));
    let landing = |draft: &DraftName| Landing {
        message: draft.to_string(),
        timestamp: 0,
    };

    let first = tokio::spawn({
        let (service, ada, left, landing, id) = (
            service.clone(),
            ada.clone(),
            left.clone(),
            landing(&left),
            repo.id,
        );
        async move { service.land(&ada, id, &left, landing, None).await }
    });
    timeout(STEP_BOUND, after.entered.notified()).await.unwrap();
    // The first landing has swapped `main` and waits in `after_landing`.
    let second = timeout(
        STEP_BOUND,
        service.land(&ada, repo.id, &right, landing(&right), None),
    )
    .await
    .expect("the second landing waited for the first's after_landing")
    .unwrap();
    after.release.notify_one();
    let first = first.await.unwrap().unwrap();

    assert_eq!(repo.main().await, Some(second.changeset));
    assert_eq!(
        harness
            .log()
            .get(repo.id, second.changeset)
            .await
            .unwrap()
            .parents,
        [first.changeset]
    );
}

/// A changeset log that counts the chain reads and the single-changeset reads it is asked for.
struct CountsReads {
    inner: Arc<dyn ChangesetLog>,
    chains: AtomicU32,
    gets: AtomicU32,
}

#[async_trait::async_trait]
impl ChangesetLog for CountsReads {
    async fn append(
        &self,
        repository: RepositoryId,
        changeset: Changeset,
    ) -> Result<Address, ChangesetLogError> {
        self.inner.append(repository, changeset).await
    }

    async fn get(
        &self,
        repository: RepositoryId,
        id: Address,
    ) -> Result<Changeset, ChangesetLogError> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        self.inner.get(repository, id).await
    }

    async fn first_parent_chain(
        &self,
        repository: RepositoryId,
        head: Option<Address>,
        base: Option<Address>,
        limit: usize,
    ) -> Result<Option<Vec<Changeset>>, ChangesetLogError> {
        self.chains.fetch_add(1, Ordering::SeqCst);
        self.inner
            .first_parent_chain(repository, head, base, limit)
            .await
    }

    async fn read_ref(
        &self,
        repository: RepositoryId,
        name: Ref,
    ) -> Result<Option<Address>, ChangesetLogError> {
        self.inner.read_ref(repository, name).await
    }

    async fn compare_and_swap(
        &self,
        repository: RepositoryId,
        name: Ref,
        expected: Option<Address>,
        new: Address,
    ) -> Result<(), ChangesetLogError> {
        self.inner
            .compare_and_swap(repository, name, expected, new)
            .await
    }

    async fn delete_ref(
        &self,
        repository: RepositoryId,
        name: Ref,
        expected: Address,
    ) -> Result<(), ChangesetLogError> {
        self.inner.delete_ref(repository, name, expected).await
    }

    async fn folder_refs(
        &self,
        repository: RepositoryId,
    ) -> Result<BTreeMap<Path, Address>, ChangesetLogError> {
        self.inner.folder_refs(repository).await
    }

    async fn proposal_refs(
        &self,
        repository: RepositoryId,
    ) -> Result<BTreeMap<ProposalName, Address>, ChangesetLogError> {
        self.inner.proposal_refs(repository).await
    }

    async fn changesets(
        &self,
        repository: RepositoryId,
        after: Option<Address>,
        limit: usize,
    ) -> Result<Vec<(Address, Changeset)>, ChangesetLogError> {
        self.inner.changesets(repository, after, limit).await
    }
}

/// An attempt at a landing reads no changeset between its base and `main`, however many `main` is
/// ahead: what `main` changed is the difference of the folders.
pub async fn an_attempt_reads_no_changeset_between_its_base_and_main<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    seed(&repo, &ada, &[("a", "a0\n")]).await;
    let late = draft("late");
    repo.stage(&ada, &late, &[("z", "z1\n")]).await;
    for name in ["one", "two", "three"] {
        let ahead = draft(name);
        repo.stage(&ada, &ahead, &[(name, "x\n")]).await;
        repo.land(&ada, &ahead, name).await.unwrap();
    }
    let log = Arc::new(CountsReads {
        inner: harness.log().clone(),
        chains: AtomicU32::new(0),
        gets: AtomicU32::new(0),
    });
    let service = service_over(&harness, log.clone());

    let landing = Landing {
        message: "late".to_owned(),
        timestamp: 0,
    };
    let landed = service
        .land(&ada, repo.id, &late, landing, None)
        .await
        .unwrap();

    assert_eq!(repo.main().await, Some(landed.changeset));
    assert_eq!(log.chains.load(Ordering::SeqCst), 0);
    assert_eq!(log.gets.load(Ordering::SeqCst), 0);
    assert_eq!(repo.read("z").await.as_deref(), Some("z1\n"));
    assert_eq!(repo.read("one").await.as_deref(), Some("x\n"));
}

/// A path that `main` changed and then put back as it was in the draft's base does not meet the
/// draft's change of it; one that `main` left changed does.
pub async fn a_path_main_put_back_since_the_base_does_not_conflict<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    seed(&repo, &ada, &[("d/a", "a0\n"), ("d/b", "b0\n")]).await;
    let (late, clashing) = (draft("late"), draft("clashing"));
    repo.stage(&ada, &late, &[("d/a", "late\n")]).await;
    repo.stage(&ada, &clashing, &[("d/b", "late\n")]).await;
    for (n, (path, content)) in [("d/a", "a1\n"), ("d/a", "a0\n"), ("d/b", "b1\n")]
        .into_iter()
        .enumerate()
    {
        let ahead = draft(&format!("ahead-{n}"));
        repo.stage(&ada, &ahead, &[(path, content)]).await;
        repo.land(&ada, &ahead, "ahead").await.unwrap();
    }

    repo.land(&ada, &late, "late").await.unwrap();
    let refused = repo.land(&ada, &clashing, "clashing").await;

    assert_eq!(repo.read("d/a").await.as_deref(), Some("late\n"));
    assert_eq!(
        refused,
        Err(SourceControlError::Land(LandError::Conflicts(
            BTreeMap::from([(
                "d/b".parse().unwrap(),
                PathConflict::File(FileConflict::Lines)
            )])
        )))
    );
}

/// The first-parent chain runs from `head` back to `base`, exclusive, newest first, and follows
/// first parents only.
pub async fn the_first_parent_chain_runs_from_head_back_to_base_exclusive<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let first = seed(&repo, &ada, &[("a", "a0\n")]).await;
    let mut landed = vec![first];
    for name in ["one", "two"] {
        let next = draft(name);
        repo.stage(&ada, &next, &[(name, "x\n")]).await;
        landed.push(repo.land(&ada, &next, name).await.unwrap());
    }
    let (one, two) = (landed[1], landed[2]);
    let log = harness.log();
    let mut changesets = BTreeMap::new();
    for id in [first, one, two] {
        changesets.insert(id, log.get(repo.id, id).await.unwrap());
    }
    let of = |ids: &[Address]| -> Option<Vec<Changeset>> {
        Some(ids.iter().map(|id| changesets[id].clone()).collect())
    };

    let chain = |head, base| log.first_parent_chain(repo.id, head, base, usize::MAX);
    assert_eq!(
        chain(Some(two), Some(first)).await.unwrap(),
        of(&[two, one])
    );
    assert_eq!(
        chain(Some(two), None).await.unwrap(),
        of(&[two, one, first])
    );
    assert_eq!(chain(Some(two), Some(two)).await.unwrap(), Some(Vec::new()));
    assert_eq!(chain(None, None).await.unwrap(), Some(Vec::new()));
    // Control: a base that is not behind the head is not found, whichever way round.
    assert_eq!(chain(Some(first), Some(two)).await.unwrap(), None);
    assert_eq!(chain(None, Some(first)).await.unwrap(), None);
    // A base the log does not hold is not found, as a changeset the chain passes through is not.
    let elsewhere = Address::of(b"elsewhere");
    assert_eq!(
        chain(Some(two), Some(elsewhere)).await,
        Err(ChangesetLogError::NotFound(elsewhere))
    );
    assert_eq!(
        chain(None, Some(elsewhere)).await,
        Err(ChangesetLogError::NotFound(elsewhere))
    );
    // No more than `limit` changesets are read: a chain that is longer is an error, and one that
    // is exactly as long is not.
    let bounded = |head, base, limit| log.first_parent_chain(repo.id, head, base, limit);
    assert_eq!(
        bounded(Some(two), Some(first), 2).await.unwrap(),
        of(&[two, one])
    );
    assert!(matches!(
        bounded(Some(two), Some(first), 1).await,
        Err(ChangesetLogError::Backend(_))
    ));
    assert_eq!(
        bounded(Some(two), None, 3).await.unwrap(),
        of(&[two, one, first])
    );
    assert!(matches!(
        bounded(Some(two), None, 2).await,
        Err(ChangesetLogError::Backend(_))
    ));
    assert_eq!(
        bounded(Some(two), Some(two), 0).await.unwrap(),
        Some(Vec::new())
    );
    let unknown = Address::of(b"unknown");
    assert_eq!(
        chain(Some(unknown), None).await,
        Err(ChangesetLogError::NotFound(unknown))
    );

    // A second parent is not followed.
    let merge = Changeset {
        parents: vec![one, two],
        author: "ada".to_owned(),
        timestamp: 0,
        message: "merge".to_owned(),
        changes: BTreeMap::new(),
    };
    let merged = log.append(repo.id, merge.clone()).await.unwrap();
    let mut expected = of(&[one]).unwrap();
    expected.insert(0, merge);
    assert_eq!(
        chain(Some(merged), Some(first)).await.unwrap(),
        Some(expected)
    );
}

/// Stages a deletion of each of `paths` in `caller`'s draft `name`.
async fn delete<H: Deployment>(repo: &Repo<'_, H>, caller: &Caller, name: &str, paths: &[&str]) {
    for path in paths {
        repo.harness
            .source_control()
            .stage(
                caller,
                repo.id,
                &draft(name),
                path.parse().unwrap(),
                StagedChange::Deletion,
                Vec::new(),
            )
            .await
            .unwrap();
    }
}

/// The paths the changeset `id` changes.
async fn changed<H: Deployment>(repo: &Repo<'_, H>, id: Address) -> Vec<String> {
    let changeset = repo.harness.log().get(repo.id, id).await.unwrap();
    changeset.changes.keys().map(ToString::to_string).collect()
}

/// A deletion of what `main` has nothing at changes nothing: a draft of such alone is refused as
/// an empty one is and stays open, and beside a change that change alone lands. A plan and a
/// proposal of one derive its tree.
pub async fn a_deletion_of_what_main_has_not_changes_nothing<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let refused = Err(SourceControlError::Land(LandError::NothingChanged));

    delete(&repo, &ada, "early", &["gone"]).await;
    assert_eq!(repo.land(&ada, &draft("early"), "early").await, refused);

    seed(&repo, &ada, &[("f", "f1\n")]).await;
    delete(&repo, &ada, "never", &["no/such", "f/under"]).await;
    harness
        .assembly()
        .checks()
        .plan(&ada, repo.id, &draft("never"))
        .await
        .unwrap();
    harness
        .source_control()
        .put_proposal_ref(
            &ada,
            repo.id,
            &"never".parse::<ProposalName>().unwrap(),
            &draft("never"),
            None,
            Landing {
                message: "never".to_owned(),
                timestamp: 0,
            },
        )
        .await
        .unwrap();
    assert_eq!(repo.land(&ada, &draft("never"), "never").await, refused);
    harness
        .source_control()
        .workspace(&ada, repo.id, &draft("never"))
        .await
        .unwrap();

    repo.stage(&ada, &draft("mixed"), &[("h", "h1\n")]).await;
    delete(&repo, &ada, "mixed", &["gone"]).await;
    let landed = repo.land(&ada, &draft("mixed"), "mixed").await.unwrap();
    assert_eq!(changed(&repo, landed).await, ["h"]);

    // Another deletes the file first, after this draft was opened.
    delete(&repo, &ada, "late", &["f"]).await;
    delete(&repo, &ada, "first", &["f"]).await;
    let first = repo.land(&ada, &draft("first"), "first").await.unwrap();
    assert_eq!(
        repo.land(&ada, &draft("late"), "late").await,
        Err(SourceControlError::Land(LandError::AlreadyOnMain))
    );
    assert_eq!(repo.main().await, Some(first));
}

/// Changes another landed first are told apart from a draft that changes nothing, and nothing
/// lands.
pub async fn a_draft_main_has_the_changes_of_already_is_told_so<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    seed(&repo, &ada, &[("f", "f1\n")]).await;
    let (first, late) = (draft("first"), draft("late"));
    repo.stage(&ada, &first, &[("f", "f2\n")]).await;
    repo.stage(&ada, &late, &[("f", "f2\n")]).await;
    let landed = repo.land(&ada, &first, "first").await.unwrap();

    assert_eq!(
        repo.land(&ada, &late, "late").await,
        Err(SourceControlError::Land(LandError::AlreadyOnMain))
    );
    assert_eq!(repo.main().await, Some(landed));
}

/// A decision point that lets nobody read what is under `hidden/`, and otherwise answers as
/// `inner` does.
struct Unreading {
    inner: Arc<dyn AuthorisationDecision>,
}

#[async_trait::async_trait]
impl AuthorisationDecision for Unreading {
    async fn decide(
        &self,
        subject: &Caller,
        action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        match (action, resource) {
            (Action::Read, Resource::Contents { .. }) => Ok(Decision::Deny),
            (Action::Read, Resource::Path { path, .. })
                if path.to_string().starts_with("hidden/") =>
            {
                Ok(Decision::Deny)
            }
            _ => self.inner.decide(subject, action, resource).await,
        }
    }
}

/// Source control over `repo`'s deployment, asking the decision point `decision` makes of its own.
fn deciding_by<H: Deployment>(
    repo: &Repo<'_, H>,
    decision: impl FnOnce(Arc<dyn AuthorisationDecision>) -> Arc<dyn AuthorisationDecision>,
) -> SourceControlService {
    let assembly = repo.harness.assembly();
    SourceControlService::new(
        SourceControlAdapters {
            objects: assembly.objects,
            incoming: assembly.incoming,
            holds: assembly.holds,
            log: assembly.log,
            commits: assembly.commits,
            landings: assembly.landings,
            derived: assembly.derived,
            drafts: assembly.drafts,
            cache_refs: assembly.cache_refs,
            queue: assembly.queue,
            releases: assembly.releases,
            directory: assembly.directory,
            authorisation: decision(assembly.authorisation),
            definitions: assembly.definitions,
        },
        assembly.max_upload_size,
    )
}

/// Source control where whoever writes under `hidden/` may not read there.
fn unreading<H: Deployment>(repo: &Repo<'_, H>) -> SourceControlService {
    deciding_by(repo, |inner| Arc::new(Unreading { inner }))
}

/// Lands `caller`'s draft `name` through `source_control`, answering the changeset.
async fn land_by<H: Deployment>(
    source_control: &SourceControlService,
    repo: &Repo<'_, H>,
    caller: &Caller,
    name: &str,
) -> Result<Address, SourceControlError> {
    source_control
        .land(
            caller,
            repo.id,
            &draft(name),
            Landing {
                message: name.to_owned(),
                timestamp: 0,
            },
            None,
        )
        .await
        .map(|landed| landed.changeset)
}

/// Lands `caller`'s draft `name` where whoever writes under `hidden/` may not read there.
async fn land_unread<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    name: &str,
) -> Result<(), SourceControlError> {
    land_by(&unreading(repo), repo, caller, name)
        .await
        .map(|_| ())
}

/// A decision point that fails when asked whether a path under `hidden/` may be read, and
/// otherwise answers as `inner` does.
struct FailingToRead {
    inner: Arc<dyn AuthorisationDecision>,
}

#[async_trait::async_trait]
impl AuthorisationDecision for FailingToRead {
    async fn decide(
        &self,
        subject: &Caller,
        action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        match (action, resource) {
            (Action::Read, Resource::Path { path, .. })
                if path.to_string().starts_with("hidden/") =>
            {
                Err(AuthorisationError::Backend("unreachable".to_owned()))
            }
            _ => self.inner.decide(subject, action, resource).await,
        }
    }
}

/// Whether the draft's paths may be read is asked whatever `main` holds, so a failure to decide
/// it fails a landing that changes something as it fails one that changes nothing.
pub async fn reading_is_asked_of_a_landing_whatever_main_holds<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    seed(&repo, &ada, &[("hidden/f", "f1\n"), ("open/f", "f1\n")]).await;
    let failing = deciding_by(&repo, |inner| Arc::new(FailingToRead { inner }));

    for (name, content) in [("same", "f1\n"), ("other", "f2\n")] {
        repo.stage(&ada, &draft(name), &[("hidden/f", content)])
            .await;
        let failed = land_by(&failing, &repo, &ada, name).await;
        assert!(failed.is_err(), "{name}: {failed:?}");
    }
    // The control: where reading is decided, the same decision point refuses what changes nothing.
    repo.stage(&ada, &draft("open"), &[("open/f", "f1\n")])
        .await;
    assert_eq!(
        land_by(&failing, &repo, &ada, "open").await,
        Err(SourceControlError::Land(LandError::NothingChanged))
    );
}

/// What one that may not read the paths is told of the changesets it landed is the same whether
/// `main` had the content already or another, and had a file at the deleted path or none.
pub async fn an_unread_landing_is_told_alike_whatever_main_had<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    seed(&repo, &ada, &[("hidden/f", "f1\n"), ("hidden/g", "g1\n")]).await;
    let unreading = unreading(&repo);

    repo.stage(&ada, &draft("same"), &[("hidden/f", "f1\n")])
        .await;
    let same = land_by(&unreading, &repo, &ada, "same").await.unwrap();
    repo.stage(&ada, &draft("other"), &[("hidden/f", "f2\n")])
        .await;
    let other = land_by(&unreading, &repo, &ada, "other").await.unwrap();
    delete(&repo, &ada, "absent", &["hidden/gone"]).await;
    let absent = land_by(&unreading, &repo, &ada, "absent").await.unwrap();
    delete(&repo, &ada, "present", &["hidden/g"]).await;
    let present = land_by(&unreading, &repo, &ada, "present").await.unwrap();

    for (name, landed) in [
        ("same", same),
        ("other", other),
        ("absent", absent),
        ("present", present),
    ] {
        let told = unreading.changeset(&ada, repo.id, landed).await.unwrap();
        assert_eq!(told.about, None, "{name}");
        let listed = unreading
            .changesets(&ada, repo.id, Some(landed), &Prefix::whole(), 10)
            .await
            .unwrap();
        assert_eq!(listed.changesets, [], "{name}");
        // The control: one that reads the whole repository is told it.
        let whole = repo.harness.source_control();
        let told = whole.changeset(&ada, repo.id, landed).await.unwrap();
        assert_eq!(told.about.unwrap().message, name);
    }
}

/// Whoever writes a path it may not read is answered the same whether `main` has that content
/// there or another, so its answer tells nothing of what `main` holds.
pub async fn an_unread_path_put_as_it_is_is_answered_as_one_put_otherwise<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    seed(&repo, &ada, &[("hidden/f", "f1\n")]).await;

    repo.stage(&ada, &draft("same"), &[("hidden/f", "f1\n")])
        .await;
    assert_eq!(land_unread(&repo, &ada, "same").await, Ok(()));
    repo.stage(&ada, &draft("other"), &[("hidden/f", "f2\n")])
        .await;
    assert_eq!(land_unread(&repo, &ada, "other").await, Ok(()));
}

/// The same of a deletion, whether `main` has a file at the path or not.
pub async fn an_unread_path_deleted_is_answered_alike_whatever_main_has<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    seed(&repo, &ada, &[("hidden/f", "f1\n")]).await;

    delete(&repo, &ada, "absent", &["hidden/gone"]).await;
    assert_eq!(land_unread(&repo, &ada, "absent").await, Ok(()));
    delete(&repo, &ada, "present", &["hidden/f"]).await;
    assert_eq!(land_unread(&repo, &ada, "present").await, Ok(()));
}
