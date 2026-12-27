//! A revert that fails after its reservation and whose failure cannot be recorded says both.

#[cfg(test)]
pub mod common;

use std::sync::Arc;

use adapter_memory::MemoryCheckPlanning;
use app::domain::checks::check::CheckKey;
use app::domain::checks::job::{Job, JobId, JobResult, NewJob, Outcome, Produced, Resolution};
use app::domain::checks::revert::Revert;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::port::driven::checks::check_definitions::CheckDefinitions;
use app::port::driven::checks::check_planning::{CheckPlanning, CheckPlanningError};
use app::port::driving::checks::jobs::{Jobs, JobsError};
use app::port::driving::checks::revert::RevertError;
use app::port::driving::workspaces::source_control::LandError;
use app::use_case::checks::jobs::{JobsAdapters, JobsService};
use app::use_case::checks::post_land_checks::{PostLandChecks, PostLandChecksAdapters};
use app::use_case::ledger::landing_attempts::LandingAttempts;
use common::Harness;
use ledger::port::driven::ledger::LedgerError;
use test_support::contract::Deployment;
use test_support::contract::landings::Refusing;
use test_support::contract::runner_deployment::{
    RunnerDeployment, check, definitions, land, organisation, runner, text,
};

const LEDGER_DOWN: &str = "ledger down";
const RECORDING_DOWN: &str = "queue is down";

/// A check planning that refuses to record a failed revert and does everything else as
/// [`MemoryCheckPlanning`] does.
struct RecordRefusingPlanning(Arc<MemoryCheckPlanning>);

#[async_trait::async_trait]
impl CheckPlanning for RecordRefusingPlanning {
    async fn queue(&self, jobs: Vec<NewJob>) -> Result<Vec<JobId>, CheckPlanningError> {
        self.0.queue(jobs).await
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
        if matches!(revert, Revert::Failed { .. }) {
            return Err(CheckPlanningError::Backend(RECORDING_DOWN.to_owned()));
        }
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

#[tokio::test]
async fn a_failed_revert_that_cannot_be_recorded_returns_both_failures() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a", "1\n")]).await.unwrap();
    let specs = [check("unit")];
    let body = text(&specs);
    harness.teach(&body, Ok(definitions(&specs)));
    let file = harness.definitions().file().to_string();
    let bad = land(&repo, &ada, "bad", &[(&file, &body), ("a", "2\n")])
        .await
        .unwrap();
    let job = harness.jobs().claim(&bot, 0).await.unwrap().unwrap().job.id;
    let failing = Refusing::new(harness.landings(), u32::MAX, |_| {
        Err(LedgerError::Backend(LEDGER_DOWN.to_owned()))
    });
    let planning = Arc::new(RecordRefusingPlanning(harness.planning.clone()));
    let checks = Arc::new(PostLandChecks::new(
        PostLandChecksAdapters {
            objects: harness.objects.clone(),
            derived: harness.derived.clone(),
            commits: harness.commits.clone(),
            holds: harness.holds.clone(),
            landings: failing,
            log: harness.log.clone(),
            directory: harness.directory.clone(),
            queue: harness.queue.clone(),
            planning: planning.clone(),
            definitions: harness.definitions.clone(),
            owed: harness.owed.clone(),
            positions: harness.positions.clone(),
        },
        LandingAttempts::default(),
    ));
    let service = JobsService::new(
        JobsAdapters {
            registry: harness.registry.clone(),
            queue: harness.queue.clone(),
            planning,
            cache_refs: harness.cache_refs.clone(),
            objects: harness.objects.clone(),
            incoming: harness.objects.clone(),
            holds: harness.holds.clone(),
            derived: harness.derived.clone(),
            log: harness.log.clone(),
            drafts: harness.drafts.clone(),
            authorisation: harness.authorisation.clone(),
            directory: harness.directory.clone(),
            principals: harness.principals.clone(),
        },
        checks,
        30,
    );
    let result = JobResult {
        outcome: Outcome::Failed,
        exit_code: Some(1),
        output: Vec::new(),
    };

    let error = service
        .report(&bot, job, result, Produced::default(), 5)
        .await
        .unwrap_err();

    let JobsError::Revert(RevertError::Unrecorded { error, recording }) = &error else {
        panic!("expected Unrecorded, got {error:?}");
    };
    assert_eq!(
        **error,
        RevertError::Land(LandError::Ledger(LedgerError::Backend(
            LEDGER_DOWN.to_owned()
        )))
    );
    assert_eq!(
        *recording,
        CheckPlanningError::Backend(RECORDING_DOWN.to_owned())
    );
    assert_eq!(repo.main().await, Some(bad));
}
