//! The post-land checks (ADR 0035) through their interface: queuing after a landing, expiry and
//! settling an ended job.

#[cfg(test)]
pub mod common;

use std::sync::Arc;

use adapter_memory::MemoryCheckPlanning;
use app::domain::checks::check::CheckKey;
use app::domain::checks::job::{
    Job, JobId, JobResult, NewJob, Outcome, Resolution, empty_output_tree,
};
use app::domain::checks::revert::Revert;
use app::domain::checks::runner::RegistrationId;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::path::Path;
use app::domain::workspaces::draft::DraftId;
use app::port::driven::checks::cache_refs::CacheRefs;
use app::port::driven::checks::check_definitions::CheckDefinitions;
use app::port::driven::checks::check_planning::{CheckPlanning, CheckPlanningError};
use app::port::driven::checks::job_queue::{JobQueue, Reporter};
use app::port::driven::checks::runner_registry::RunnerRegistry;
use app::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use app::port::driven::workspaces::draft_store::DraftStore;
use app::port::driving::checks::jobs::Jobs;
use app::port::driving::checks::revert::{QueueChecksError, RevertError};
use app::port::driving::workspaces::source_control::{
    LandError, Landing, SourceControl, SourceControlError,
};
use app::use_case::checks::post_land_checks::{
    PostLandChecks, PostLandChecksAdapters, SettleError,
};
use app::use_case::ledger::landing_attempts::LandingAttempts;
use app::use_case::workspaces::source_control::{AfterLanding, AfterLandingError};
use common::Harness;
use test_support::contract::runner_deployment::{
    LEASE, RunnerDeployment, check, definitions, land, organisation, runner, text,
};
use test_support::contract::{Deployment, draft};

const QUEUE_DOWN: &str = "queue is down";

/// A check planning that refuses to queue and does everything else as the
/// [`MemoryCheckPlanning`] it wraps does.
struct RefusingPlanning(Arc<MemoryCheckPlanning>);

#[async_trait::async_trait]
impl CheckPlanning for RefusingPlanning {
    async fn queue(&self, _jobs: Vec<NewJob>) -> Result<Vec<JobId>, CheckPlanningError> {
        Err(CheckPlanningError::Backend(QUEUE_DOWN.to_owned()))
    }

    async fn resolve(
        &self,
        job: JobId,
        resolution: Resolution,
    ) -> Result<bool, CheckPlanningError> {
        self.0.resolve(job, resolution).await
    }

    async fn passed_with_key(
        &self,
        repository: RepositoryId,
        key: CheckKey,
    ) -> Result<Option<Address>, CheckPlanningError> {
        self.0.passed_with_key(repository, key).await
    }

    async fn record_failed(&self, job: NewJob, output: Vec<u8>) -> Result<Job, CheckPlanningError> {
        self.0.record_failed(job, output).await
    }

    async fn reserve_revert(&self, job: JobId) -> Result<bool, CheckPlanningError> {
        self.0.reserve_revert(job).await
    }

    async fn record_revert(&self, job: JobId, revert: Revert) -> Result<Job, CheckPlanningError> {
        self.0.record_revert(job, revert).await
    }

    async fn of_changeset(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<Vec<Job>, CheckPlanningError> {
        self.0.of_changeset(repository, changeset).await
    }
}

fn adapters(harness: &Harness, planning: Arc<dyn CheckPlanning>) -> PostLandChecksAdapters {
    PostLandChecksAdapters {
        objects: harness.objects().clone(),
        derived: harness.derived().clone(),
        commits: harness.commits().clone(),
        holds: harness.holds().clone(),
        landings: harness.landings(),
        log: harness.log().clone(),
        directory: harness.directory().clone(),
        queue: harness.queue.clone(),
        planning,
        definitions: harness.definitions().clone(),
        owed: harness.owed().clone(),
    }
}

#[cfg(test)]
fn result(outcome: Outcome) -> JobResult {
    JobResult {
        outcome,
        exit_code: Some(i32::from(outcome != Outcome::Passed)),
        output: Vec::new(),
    }
}

/// A repository with `a` changed by a landing that defines one blocking check, the job of which a
/// runner has claimed at time 0, and what is needed to end it.
struct HeldJob<'a> {
    repo: test_support::contract::Repo<'a, Harness>,
    bad: Address,
    job: Job,
    runners: Vec<RegistrationId>,
}

#[cfg(test)]
async fn claimed(harness: &Harness) -> HeldJob<'_> {
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a", "1\n")]).await.unwrap();
    let specs = [check("unit")];
    let body = text(&specs);
    harness.teach(&body, Ok(definitions(&specs)));
    let file = harness.definitions().file().to_string();
    let bad = land(&repo, &ada, "bad", &[(&file, &body), ("a", "2\n")])
        .await
        .unwrap();
    let job = harness.jobs().claim(&bot, 0).await.unwrap().unwrap().job;
    let runners = harness
        .registry
        .of_principal(bot.principal().id())
        .await
        .unwrap()
        .iter()
        .map(|registration| registration.id)
        .collect();
    HeldJob {
        repo,
        bad,
        job,
        runners,
    }
}

#[tokio::test]
async fn a_landing_whose_checks_cannot_be_queued_names_the_queue() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let specs = [check("unit")];
    let body = text(&specs);
    harness.teach(&body, Ok(definitions(&specs)));
    let file = harness.definitions().file().to_string();
    let name = draft("checks");
    repo.stage(&ada, &name, &[(&file, &body)]).await;
    let landing = Landing {
        message: "checks".to_owned(),
        timestamp: 0,
    };
    let landed = harness
        .source_control()
        .land(&ada, repo.id, &name, landing, None)
        .await
        .unwrap()
        .changeset;
    let refusing = Arc::new(RefusingPlanning(harness.planning.clone()));
    let checks = PostLandChecks::new(
        adapters(&harness, refusing.clone()),
        LandingAttempts::default(),
    );

    let error = checks.after_landing(repo.id, landed, 0).await.unwrap_err();

    assert_eq!(
        error,
        AfterLandingError::Queue(QueueChecksError::Planning(CheckPlanningError::Backend(
            QUEUE_DOWN.to_owned()
        )))
    );
    assert!(
        harness
            .planning
            .of_changeset(repo.id, landed)
            .await
            .unwrap()
            .is_empty()
    );
    let checks = PostLandChecks::new(
        adapters(&harness, harness.planning.clone()),
        LandingAttempts::default(),
    );
    checks.after_landing(repo.id, landed, 0).await.unwrap();
    let queued = harness
        .planning
        .of_changeset(repo.id, landed)
        .await
        .unwrap();
    assert_eq!(queued.len(), 1);
}

#[tokio::test]
async fn a_landing_whose_checks_cannot_be_queued_still_landed_and_says_so() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let specs = [check("unit")];
    let body = text(&specs);
    harness.teach(&body, Ok(definitions(&specs)));
    let file = harness.definitions().file().to_string();
    let name = draft("checks");
    repo.stage(&ada, &name, &[(&file, &body)]).await;
    let refusing = Arc::new(RefusingPlanning(harness.planning.clone()));
    let checked = harness
        .source_control()
        .with_after_landing(PostLandChecks::new(
            adapters(&harness, refusing.clone()),
            LandingAttempts::default(),
        ));

    let landing = Landing {
        message: "checks".to_owned(),
        timestamp: 0,
    };
    let error = checked
        .land(&ada, repo.id, &name, landing, None)
        .await
        .unwrap_err();

    let landed = repo.main().await.expect("the changeset landed");
    let SourceControlError::Land(LandError::ChecksNotQueued {
        landed: named,
        cause,
    }) = &error
    else {
        panic!("expected ChecksNotQueued, got {error:?}");
    };
    assert_eq!(*named, landed);
    assert!(cause.contains(QUEUE_DOWN), "{cause}");
    let message = error.to_string();
    assert!(message.contains(&landed.to_string()), "{message}");
    assert!(message.contains("landed"), "{message}");
    assert!(message.contains("not queued"), "{message}");
}

#[tokio::test]
async fn settling_a_failed_blocking_job_reverts_its_changeset() {
    let harness = Harness::start().await;
    let held = claimed(&harness).await;
    let ended = harness
        .queue
        .complete(
            held.job.id,
            &held.runners,
            result(Outcome::Failed),
            empty_output_tree(),
            Reporter::Runner,
        )
        .await
        .unwrap();
    let checks = PostLandChecks::new(
        adapters(&harness, harness.planning.clone()),
        LandingAttempts::default(),
    );

    checks.settle(&ended, 5).await.unwrap();

    let reverted = held.repo.main().await.unwrap();
    assert_ne!(reverted, held.bad);
    assert_eq!(held.repo.read("a").await.as_deref(), Some("1\n"));
    let recorded = harness
        .planning
        .of_changeset(held.repo.id, held.bad)
        .await
        .unwrap();
    assert_eq!(recorded[0].revert, Some(Revert::Landed(reverted)));
}

#[tokio::test]
async fn settling_the_last_passing_blocking_job_moves_last_green() {
    let harness = Harness::start().await;
    let held = claimed(&harness).await;
    let before = harness
        .log
        .read_ref(held.repo.id, Ref::LastGreen)
        .await
        .unwrap();
    assert_ne!(before, Some(held.bad));
    let ended = harness
        .queue
        .complete(
            held.job.id,
            &held.runners,
            result(Outcome::Passed),
            empty_output_tree(),
            Reporter::Runner,
        )
        .await
        .unwrap();
    let checks = PostLandChecks::new(
        adapters(&harness, harness.planning.clone()),
        LandingAttempts::default(),
    );

    checks.settle(&ended, 5).await.unwrap();

    let after = harness
        .log
        .read_ref(held.repo.id, Ref::LastGreen)
        .await
        .unwrap();
    assert_eq!(after, Some(held.bad));
    assert_eq!(held.repo.main().await, Some(held.bad));
}

#[tokio::test]
async fn expiring_a_blocking_job_past_its_timeout_reverts_its_changeset() {
    let harness = Harness::start().await;
    let held = claimed(&harness).await;
    let checks = PostLandChecks::new(
        adapters(&harness, harness.planning.clone()),
        LandingAttempts::default(),
    );

    let timeout = i64::try_from(held.job.check.timeout.seconds()).unwrap();

    checks.expire(LEASE - 1).await.unwrap();
    assert_eq!(held.repo.main().await, Some(held.bad));

    checks.expire(timeout).await.unwrap();
    let reverted = held.repo.main().await.unwrap();
    assert_ne!(reverted, held.bad);
    assert_eq!(held.repo.read("a").await.as_deref(), Some("1\n"));
}

#[tokio::test]
async fn a_revert_whose_checks_cannot_be_queued_has_landed_and_names_the_queue() {
    let harness = Harness::start().await;
    let held = claimed(&harness).await;
    let ended = harness
        .queue
        .complete(
            held.job.id,
            &held.runners,
            result(Outcome::Failed),
            empty_output_tree(),
            Reporter::Runner,
        )
        .await
        .unwrap();
    let refusing = Arc::new(RefusingPlanning(harness.planning.clone()));
    let checks = PostLandChecks::new(
        adapters(&harness, refusing.clone()),
        LandingAttempts::default(),
    );

    let error = checks.settle(&ended, 5).await.unwrap_err();

    assert_eq!(
        error,
        SettleError::Revert(RevertError::ChecksNotQueued(QueueChecksError::Planning(
            CheckPlanningError::Backend(QUEUE_DOWN.to_owned())
        )))
    );
    assert_ne!(held.repo.main().await, Some(held.bad));
}

#[tokio::test]
async fn a_landing_whose_checks_cannot_be_queued_still_removes_the_workspaces_cache_refs() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let specs = [check("unit")];
    let body = text(&specs);
    harness.teach(&body, Ok(definitions(&specs)));
    let file = harness.definitions().file().to_string();
    let name = draft("checks");
    repo.stage(&ada, &name, &[(&file, &body)]).await;
    let id = DraftId {
        principal: ada.principal().id(),
        name: name.clone(),
    };
    let instance = harness.drafts().get(repo.id, &id).await.unwrap().instance;
    let cache: Path = "target".parse().unwrap();
    assert!(
        harness
            .cache_refs()
            .create_workspace_cache_ref(repo.id, instance, &cache, empty_output_tree())
            .await
            .unwrap()
    );
    let refusing = Arc::new(RefusingPlanning(harness.planning.clone()));
    let checked = harness
        .source_control()
        .with_after_landing(PostLandChecks::new(
            adapters(&harness, refusing),
            LandingAttempts::default(),
        ));

    let landing = Landing {
        message: "checks".to_owned(),
        timestamp: 0,
    };
    let error = checked
        .land(&ada, repo.id, &name, landing, None)
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        SourceControlError::Land(LandError::ChecksNotQueued { .. })
    ));
    let left = harness
        .cache_refs()
        .workspace_cache_ref(repo.id, instance, &cache)
        .await
        .unwrap();
    assert_eq!(left, None);
}
