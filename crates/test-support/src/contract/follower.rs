//! The checks follow `main` from a position (ADR 0118, ADR 0129): what arrived is planned, once,
//! whoever else plans it, and a landing waits for none of it.

use std::sync::Arc;

use app::domain::checks::check::CheckKey;
use app::domain::checks::job::{CacheKey, CacheRef, Job, JobId, NewJob, Resolution};
use app::domain::checks::revert::Revert;
use app::domain::organisation::principal::Caller;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::path::{Path, Prefix};
use app::domain::workspaces::draft::Instance;
use app::port::driven::checks::cache_refs::{CacheRefs, CacheRefsError};
use app::port::driven::checks::check_definitions::CheckDefinitions;
use app::port::driven::checks::check_planning::{CheckPlanning, CheckPlanningError};
use app::port::driven::checks::check_positions::{Behind, CheckPositions, CheckPositionsError};
use app::port::driven::checks::owed_checks::{OwedCheck, OwedChecks, OwedChecksError};
use app::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use app::port::driven::organisation::membership::Access;
use app::port::driving::checks::Checks;
use app::port::driving::workspaces::source_control::{Landing, SourceControl};
use app::use_case::assembly::{Assembly, check_follower};
use app::use_case::checks::check_follower::{CheckFollower, LEASE, Pass};
use app::use_case::checks::post_land_checks::PostLandChecks;
use app::use_case::ledger::landing_attempts::LandingAttempts;

use super::partial_reader::member;
use super::runner_deployment::{RunnerDeployment, check, definitions, text};
use super::{At, Deployment, Repo, draft};

/// A follower over `assembly` whose clock is at `now`.
fn follower(assembly: &Assembly, now: i64) -> CheckFollower<At> {
    check_follower(
        assembly.post_land_checks_adapters(),
        assembly.marks.clone(),
        assembly.attempts,
        Arc::new(At(now)),
    )
}

/// The second a claim taken at 0 has lapsed by.
fn lapsed() -> i64 {
    i64::try_from(LEASE.as_secs()).unwrap()
}

/// Lands `files` as `name` and plans nothing, as a landing does.
async fn landed<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    name: &str,
    files: &[(&str, &str)],
) -> Address {
    let name = draft(name);
    repo.stage(caller, &name, files).await;
    repo.land(caller, &name, "change").await.unwrap()
}

/// Lands the check file that defines one blocking check, `unit`, and returns the changeset.
async fn defines_a_check<H: RunnerDeployment>(repo: &Repo<'_, H>, caller: &Caller) -> Address {
    let specs = [check("unit")];
    let body = text(&specs);
    repo.harness.teach(&body, Ok(definitions(&specs)));
    let file = repo.harness.definitions().file().to_string();
    landed(repo, caller, "checks", &[(&file, &body)]).await
}

/// Lands `count` changesets, one after another, and returns them.
async fn many<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    named: &str,
    count: usize,
) -> Vec<Address> {
    let mut changesets = Vec::new();
    for number in 0..count {
        let name = format!("{named}-{number}");
        let content = format!("{number}\n");
        changesets.push(landed(repo, caller, &name, &[(&name, &content)]).await);
    }
    changesets
}

/// The jobs of `changeset`.
async fn jobs<H: Deployment>(repo: &Repo<'_, H>, changeset: Address) -> Vec<Job> {
    repo.harness
        .planning()
        .of_changeset(repo.id, changeset)
        .await
        .unwrap()
}

/// What a server of the previous version does after a landing of its own, and what its relay does
/// with an entry: queues the checks and deletes the entry.
async fn previous_server_queues<H: Deployment>(repo: &Repo<'_, H>, changeset: Address) {
    let checks = PostLandChecks::new(
        repo.harness.assembly().post_land_checks_adapters(),
        LandingAttempts::default(),
    );
    let owed = OwedCheck {
        repository: repo.id,
        changeset,
    };
    checks.queue_owed(owed, 0).await.unwrap();
}

/// A follower that was stopped while a repository took 100 landings plans each of them once,
/// whether or not the repository had a position.
pub async fn a_follower_stopped_for_100_landings_plans_each_once<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    for name in ["new", "followed"] {
        let repo = harness.repository(&ada, name).await;
        let first = defines_a_check(&repo, &ada).await;
        if name == "followed" {
            harness.follow().await;
        }
        let mut changesets = many(&repo, &ada, name, 100).await;
        changesets.push(first);

        let assembly = harness.assembly();
        assert_eq!(follower(&assembly, 0).pass().await, Pass::Planned);
        assert_eq!(follower(&assembly, lapsed()).pass().await, Pass::Idle);

        for changeset in changesets {
            assert_eq!(jobs(&repo, changeset).await.len(), 1, "{name} {changeset}");
        }
    }
}

/// Planning that fails leaves the position before the changeset it failed on, and whoever claims
/// the repository after the claim has lapsed plans from there.
pub async fn a_changeset_that_cannot_be_planned_is_tried_again_and_nothing_is_passed_over<
    H: RunnerDeployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let first = defines_a_check(&repo, &ada).await;
    harness.follow().await;
    let changesets = many(&repo, &ada, "change", 3).await;
    let failing = Assembly {
        planning: Arc::new(Down),
        ..harness.assembly()
    };
    let working = harness.assembly();

    assert_eq!(follower(&failing, 0).pass().await, Pass::Failed);
    assert_eq!(follower(&working, 0).pass().await, Pass::Idle);
    assert_eq!(follower(&working, lapsed()).pass().await, Pass::Planned);

    for changeset in changesets.into_iter().chain([first]) {
        assert_eq!(jobs(&repo, changeset).await.len(), 1, "{changeset}");
    }
}

/// A landing succeeds where every adapter of the checks fails.
pub async fn a_landing_succeeds_with_every_checks_adapter_failing<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let name = draft("work");
    repo.stage(&ada, &name, &[("a", "1\n")]).await;
    let source_control = Assembly {
        planning: Arc::new(Down),
        cache_refs: Arc::new(Down),
        owed: Arc::new(Down),
        positions: Arc::new(Down),
        ..harness.assembly()
    }
    .source_control();
    let landing = Landing {
        message: "work".to_owned(),
        timestamp: 0,
    };

    let landed = source_control
        .land(&ada, repo.id, &name, landing, None)
        .await
        .unwrap();

    assert_eq!(repo.main().await, Some(landed.changeset));
}

/// While a server of the previous version runs beside this one, and after one took its place
/// again, each changeset gets its checks once, whichever of the two queued them first.
pub async fn each_changeset_is_planned_once_beside_a_server_of_the_previous_version<
    H: RunnerDeployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let mut all = vec![defines_a_check(&repo, &ada).await];
    harness.follow().await;

    // Mixed: the previous version queues its own landing before the follower sees it, and after.
    let before = landed(&repo, &ada, "before", &[("before", "1\n")]).await;
    previous_server_queues(&repo, before).await;
    harness.follow().await;
    let after = landed(&repo, &ada, "after", &[("after", "1\n")]).await;
    harness.follow().await;
    previous_server_queues(&repo, after).await;
    all.extend([before, after]);

    // Rolled back: only the previous version runs, and leaves the position where it was.
    for changeset in many(&repo, &ada, "rolled-back", 2).await {
        previous_server_queues(&repo, changeset).await;
        all.push(changeset);
    }
    // One it had not got to when this version took its place again.
    all.push(landed(&repo, &ada, "unqueued", &[("unqueued", "1\n")]).await);
    harness.follow().await;

    for changeset in all {
        assert_eq!(jobs(&repo, changeset).await.len(), 1, "{changeset}");
    }
}

/// A repository without a position that owes nothing is planned at its head alone: what came
/// before was queued by whoever owed it, or is history that was imported.
pub async fn a_repository_with_no_position_that_owes_nothing_is_planned_at_its_head<
    H: RunnerDeployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let first = defines_a_check(&repo, &ada).await;
    let head = landed(&repo, &ada, "head", &[("head", "1\n")]).await;
    for changeset in [first, head] {
        let owed = OwedCheck {
            repository: repo.id,
            changeset,
        };
        harness.owed().delete(owed).await.unwrap();
    }

    harness.follow().await;

    assert_eq!(jobs(&repo, head).await.len(), 1);
    assert!(jobs(&repo, first).await.is_empty());
}

/// Where `main` no longer holds the changeset the position names, its head alone is planned.
pub async fn a_position_that_is_not_on_main_plans_its_head_alone<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let first = defines_a_check(&repo, &ada).await;
    harness.follow().await;
    let left = landed(&repo, &ada, "left", &[("left", "1\n")]).await;
    harness.follow().await;
    harness
        .log()
        .compare_and_swap(repo.id, Ref::Main, Some(left), first)
        .await
        .unwrap();
    let below = landed(&repo, &ada, "below", &[("below", "1\n")]).await;
    let head = landed(&repo, &ada, "head", &[("head", "1\n")]).await;

    harness.follow().await;

    assert_eq!(jobs(&repo, head).await.len(), 1);
    assert!(jobs(&repo, below).await.is_empty());
}

/// What `caller` is told of `changeset`: whether its checks are planned, and how many jobs it is
/// shown.
async fn told<H: RunnerDeployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    changeset: Address,
) -> (bool, usize) {
    let checks = repo
        .harness
        .checks()
        .checks_of(caller, repo.id, changeset, 0)
        .await
        .unwrap();
    (checks.planned, checks.jobs.len())
}

/// A changeset on `main` is not said to be planned until the position has passed it, to whoever
/// asks, and is from then on, with checks or without. One that is not on `main` waits for nothing.
pub async fn a_changeset_is_planned_once_the_position_has_passed_it<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let rae = member(&harness, &ada, "rae", &[("docs", Access::Read)]).await;
    let none = landed(&repo, &ada, "none", &[("none", "1\n")]).await;
    assert_eq!(told(&repo, &ada, none).await, (false, 0));
    harness.follow().await;
    assert_eq!(told(&repo, &ada, none).await, (true, 0));

    let checked = defines_a_check(&repo, &ada).await;
    assert_eq!(told(&repo, &ada, checked).await, (false, 0));
    assert_eq!(told(&repo, &rae, checked).await, (false, 0));
    assert_eq!(told(&repo, &ada, none).await, (true, 0));
    harness.follow().await;
    assert_eq!(told(&repo, &ada, checked).await, (true, 1));
    assert_eq!(told(&repo, &rae, checked).await, (true, 0));

    let elsewhere = Address::of(b"not on main");
    assert_eq!(told(&repo, &ada, elsewhere).await, (true, 0));
}

/// A claim is one caller's until it lapses or is released, and a position moves only from where
/// the caller read it.
pub async fn a_repository_is_claimed_by_one_until_the_claim_lapses<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let positions = harness.positions();
    assert_eq!(positions.claim(0, 60).await.unwrap(), None);
    let first = landed(&repo, &ada, "first", &[("a", "1\n")]).await;
    let second = landed(&repo, &ada, "second", &[("a", "2\n")]).await;
    let behind = |planned| Behind {
        repository: repo.id,
        planned,
        main: second,
    };

    assert_eq!(positions.claim(0, 60).await.unwrap(), Some(behind(None)));
    assert_eq!(positions.claim(59, 60).await.unwrap(), None);
    assert!(
        positions
            .advance(repo.id, None, first, Some(1), 120)
            .await
            .unwrap()
    );
    assert!(
        !positions
            .advance(repo.id, None, second, None, 120)
            .await
            .unwrap()
    );
    assert_eq!(positions.claim(119, 60).await.unwrap(), None);
    assert_eq!(
        positions.claim(120, 60).await.unwrap(),
        Some(behind(Some(first)))
    );
    positions.release(repo.id).await.unwrap();
    assert_eq!(
        positions.claim(120, 60).await.unwrap(),
        Some(behind(Some(first)))
    );
    assert!(
        positions
            .advance(repo.id, Some(first), second, None, 180)
            .await
            .unwrap()
    );
    positions.release(repo.id).await.unwrap();
    assert_eq!(positions.claim(1000, 60).await.unwrap(), None);
}

/// An adapter of the checks that is down.
struct Down;

const DOWN: &str = "down";

fn planning_down() -> CheckPlanningError {
    CheckPlanningError::Backend(DOWN.to_owned())
}

fn cache_down() -> CacheRefsError {
    CacheRefsError::Backend(DOWN.to_owned())
}

fn owed_down() -> OwedChecksError {
    OwedChecksError::Backend(DOWN.to_owned())
}

fn positions_down() -> CheckPositionsError {
    CheckPositionsError::Backend(DOWN.to_owned())
}

#[async_trait::async_trait]
impl CheckPlanning for Down {
    async fn queue(&self, _jobs: Vec<NewJob>) -> Result<Vec<JobId>, CheckPlanningError> {
        Err(planning_down())
    }

    async fn resolve(
        &self,
        _job: JobId,
        _resolution: Resolution,
    ) -> Result<bool, CheckPlanningError> {
        Err(planning_down())
    }

    async fn passed_with_key(
        &self,
        _repository: RepositoryId,
        _key: CheckKey,
    ) -> Result<Option<Address>, CheckPlanningError> {
        Err(planning_down())
    }

    async fn record_failed(
        &self,
        _job: NewJob,
        _output: Vec<u8>,
    ) -> Result<Job, CheckPlanningError> {
        Err(planning_down())
    }

    async fn reserve_revert(&self, _job: JobId) -> Result<bool, CheckPlanningError> {
        Err(planning_down())
    }

    async fn record_revert(&self, _job: JobId, _revert: Revert) -> Result<Job, CheckPlanningError> {
        Err(planning_down())
    }

    async fn of_changeset(
        &self,
        _repository: RepositoryId,
        _changeset: Address,
    ) -> Result<Vec<Job>, CheckPlanningError> {
        Err(planning_down())
    }
}

#[async_trait::async_trait]
impl CacheRefs for Down {
    async fn cache_ref(
        &self,
        _repository: RepositoryId,
        _key: &CacheKey,
    ) -> Result<Option<CacheRef>, CacheRefsError> {
        Err(cache_down())
    }

    async fn advance_cache_ref(
        &self,
        _repository: RepositoryId,
        _key: &CacheKey,
        _from: Option<Address>,
        _to: CacheRef,
    ) -> Result<bool, CacheRefsError> {
        Err(cache_down())
    }

    async fn folder_cache_refs(
        &self,
        _repository: RepositoryId,
        _folder: &Prefix,
        _path: &Path,
    ) -> Result<Vec<(CacheKey, CacheRef)>, CacheRefsError> {
        Err(cache_down())
    }

    async fn workspace_cache_ref(
        &self,
        _repository: RepositoryId,
        _instance: Instance,
        _path: &Path,
    ) -> Result<Option<Address>, CacheRefsError> {
        Err(cache_down())
    }

    async fn create_workspace_cache_ref(
        &self,
        _repository: RepositoryId,
        _instance: Instance,
        _path: &Path,
        _tree: Address,
    ) -> Result<bool, CacheRefsError> {
        Err(cache_down())
    }

    async fn move_workspace_cache_ref(
        &self,
        _repository: RepositoryId,
        _instance: Instance,
        _path: &Path,
        _from: Address,
        _to: Address,
    ) -> Result<bool, CacheRefsError> {
        Err(cache_down())
    }

    async fn remove_workspace_cache_refs(
        &self,
        _repository: RepositoryId,
        _instance: Instance,
    ) -> Result<(), CacheRefsError> {
        Err(cache_down())
    }

    async fn trees(&self, _repository: RepositoryId) -> Result<Vec<Address>, CacheRefsError> {
        Err(cache_down())
    }
}

#[async_trait::async_trait]
impl OwedChecks for Down {
    async fn of(
        &self,
        _repository: RepositoryId,
    ) -> Result<std::collections::BTreeSet<Address>, OwedChecksError> {
        Err(owed_down())
    }

    async fn delete(&self, _owed: OwedCheck) -> Result<(), OwedChecksError> {
        Err(owed_down())
    }
}

#[async_trait::async_trait]
impl CheckPositions for Down {
    async fn claim(&self, _now: i64, _lease: i64) -> Result<Option<Behind>, CheckPositionsError> {
        Err(positions_down())
    }

    async fn advance(
        &self,
        _repository: RepositoryId,
        _expected: Option<Address>,
        _planned: Address,
        _ledger_position: Option<i64>,
        _lease_expires_at: i64,
    ) -> Result<bool, CheckPositionsError> {
        Err(positions_down())
    }

    async fn planned(
        &self,
        _repository: RepositoryId,
    ) -> Result<Option<Address>, CheckPositionsError> {
        Err(positions_down())
    }

    async fn release(&self, _repository: RepositoryId) -> Result<(), CheckPositionsError> {
        Err(positions_down())
    }
}
