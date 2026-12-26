//! A revert that fails after its reservation and whose failure cannot be recorded says both.

#[cfg(test)]
pub mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use adapter_memory::MemoryJobQueue;
use app::domain::access::principal::PrincipalId;
use app::domain::checks::check::CheckKey;
use app::domain::checks::job::{
    Heartbeat, Job, JobId, JobResult, NewJob, Outcome, Produced, Resolution,
};
use app::domain::checks::job_token::JobTokenHash;
use app::domain::checks::pool::{InstanceName, InstanceRecord, RunnerStatement};
use app::domain::checks::run::{NewRun, Run, RunId, RunResult};
use app::domain::checks::runner::RegistrationId;
use app::domain::source::address::Address;
use app::domain::source::changeset::Changeset;
use app::domain::source::draft::Instance;
use app::domain::source::path::Path;
use app::domain::source::proposal::ProposalName;
use app::domain::source::revert::Revert;
use app::domain::tenancy::name::{DraftName, OrganisationName};
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::checks::check_definitions::CheckDefinitions;
use app::port::driven::checks::job_queue::{
    JobQueue, JobQueueError, Referenced, Reporter, TokenClaim,
};
use app::port::driven::source::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use app::port::driving::checks::jobs::{Jobs, JobsError};
use app::port::driving::checks::revert::RevertError;
use app::port::driving::source::source_control::LandError;
use app::use_case::checks::jobs::{JobsAdapters, JobsService};
use app::use_case::checks::post_land_checks::{PostLandChecks, PostLandChecksAdapters};
use app::use_case::source::landing_attempts::LandingAttempts;
use common::Harness;
use test_support::contract::Deployment;
use test_support::contract::runner_deployment::{
    RunnerDeployment, check, definitions, land, organisation, runner, text,
};

const LOG_DOWN: &str = "log down";
const RECORDING_DOWN: &str = "queue is down";

/// A log that fails every move of `main` and otherwise is the one it wraps.
struct FailsMainSwap(Arc<adapter_memory::MemoryChangesetLog>);

#[async_trait::async_trait]
impl ChangesetLog for FailsMainSwap {
    async fn changesets(
        &self,
        repository: RepositoryId,
        after: Option<Address>,
        limit: usize,
    ) -> Result<Vec<(Address, Changeset)>, ChangesetLogError> {
        self.0.changesets(repository, after, limit).await
    }

    async fn append(
        &self,
        repository: RepositoryId,
        changeset: Changeset,
    ) -> Result<Address, ChangesetLogError> {
        self.0.append(repository, changeset).await
    }

    async fn get(
        &self,
        repository: RepositoryId,
        id: Address,
    ) -> Result<Changeset, ChangesetLogError> {
        self.0.get(repository, id).await
    }

    async fn first_parent_chain(
        &self,
        repository: RepositoryId,
        head: Option<Address>,
        base: Option<Address>,
        limit: usize,
    ) -> Result<Option<Vec<Changeset>>, ChangesetLogError> {
        self.0
            .first_parent_chain(repository, head, base, limit)
            .await
    }

    async fn read_ref(
        &self,
        repository: RepositoryId,
        name: Ref,
    ) -> Result<Option<Address>, ChangesetLogError> {
        self.0.read_ref(repository, name).await
    }

    async fn compare_and_swap(
        &self,
        repository: RepositoryId,
        name: Ref,
        expected: Option<Address>,
        new: Address,
    ) -> Result<(), ChangesetLogError> {
        if name == Ref::Main {
            return Err(ChangesetLogError::Backend(LOG_DOWN.to_owned()));
        }
        self.0
            .compare_and_swap(repository, name, expected, new)
            .await
    }

    async fn delete_ref(
        &self,
        repository: RepositoryId,
        name: Ref,
        expected: Address,
    ) -> Result<(), ChangesetLogError> {
        self.0.delete_ref(repository, name, expected).await
    }

    async fn folder_refs(
        &self,
        repository: RepositoryId,
    ) -> Result<BTreeMap<Path, Address>, ChangesetLogError> {
        self.0.folder_refs(repository).await
    }

    async fn proposal_refs(
        &self,
        repository: RepositoryId,
    ) -> Result<BTreeMap<ProposalName, Address>, ChangesetLogError> {
        self.0.proposal_refs(repository).await
    }
}

/// A queue that refuses to record a failed revert and does everything else as [`MemoryJobQueue`]
/// does.
struct RecordRefusingQueue(Arc<MemoryJobQueue>);

#[async_trait::async_trait]
impl JobQueue for RecordRefusingQueue {
    async fn referenced(&self, repository: RepositoryId) -> Result<Referenced, JobQueueError> {
        self.0.referenced(repository).await
    }

    async fn queue(&self, jobs: Vec<NewJob>) -> Result<Vec<JobId>, JobQueueError> {
        self.0.queue(jobs).await
    }

    async fn open_runs(
        &self,
        repository: RepositoryId,
        principal: PrincipalId,
        draft: &DraftName,
        instance: Instance,
    ) -> Result<Vec<RunId>, JobQueueError> {
        self.0
            .open_runs(repository, principal, draft, instance)
            .await
    }

    async fn resolve(&self, job: JobId, resolution: Resolution) -> Result<bool, JobQueueError> {
        self.0.resolve(job, resolution).await
    }

    async fn passed_with_key(
        &self,
        repository: RepositoryId,
        key: CheckKey,
    ) -> Result<Option<Address>, JobQueueError> {
        self.0.passed_with_key(repository, key).await
    }

    async fn record_failed(&self, job: NewJob, output: Vec<u8>) -> Result<Job, JobQueueError> {
        self.0.record_failed(job, output).await
    }

    async fn claim(
        &self,
        registrations: &[RegistrationId],
        runner: &RunnerStatement,
        now: i64,
        lease: i64,
        token: JobTokenHash,
    ) -> Result<Option<Job>, JobQueueError> {
        self.0.claim(registrations, runner, now, lease, token).await
    }

    async fn heartbeat(
        &self,
        job: JobId,
        runners: &[RegistrationId],
        now: i64,
        lease: i64,
    ) -> Result<Heartbeat, JobQueueError> {
        self.0.heartbeat(job, runners, now, lease).await
    }

    async fn running(&self, job: JobId, runners: &[RegistrationId]) -> Result<Job, JobQueueError> {
        self.0.running(job, runners).await
    }

    async fn complete(
        &self,
        job: JobId,
        runners: &[RegistrationId],
        result: JobResult,
        output_tree: Address,
        reporter: Reporter,
    ) -> Result<Job, JobQueueError> {
        self.0
            .complete(job, runners, result, output_tree, reporter)
            .await
    }

    async fn cancel(
        &self,
        organisation: &OrganisationName,
        job: JobId,
    ) -> Result<Job, JobQueueError> {
        self.0.cancel(organisation, job).await
    }

    async fn reserve_revert(&self, job: JobId) -> Result<bool, JobQueueError> {
        self.0.reserve_revert(job).await
    }

    async fn record_revert(&self, job: JobId, revert: Revert) -> Result<Job, JobQueueError> {
        if matches!(revert, Revert::Failed { .. }) {
            return Err(JobQueueError::Backend(RECORDING_DOWN.to_owned()));
        }
        self.0.record_revert(job, revert).await
    }

    async fn of_changeset(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<Vec<Job>, JobQueueError> {
        self.0.of_changeset(repository, changeset).await
    }

    async fn queue_run(&self, run: NewRun) -> Result<Run, JobQueueError> {
        self.0.queue_run(run).await
    }

    async fn run(&self, run: RunId) -> Result<Run, JobQueueError> {
        self.0.run(run).await
    }

    async fn cancel_run(&self, run: RunId) -> Result<Run, JobQueueError> {
        self.0.cancel_run(run).await
    }

    async fn latest_run(
        &self,
        repository: RepositoryId,
        principal: PrincipalId,
        draft: &DraftName,
        instance: Instance,
    ) -> Result<Option<Run>, JobQueueError> {
        self.0
            .latest_run(repository, principal, draft, instance)
            .await
    }

    async fn claim_run(
        &self,
        registrations: &[RegistrationId],
        runner: &RunnerStatement,
        now: i64,
        lease: i64,
        token: JobTokenHash,
    ) -> Result<Option<Run>, JobQueueError> {
        self.0
            .claim_run(registrations, runner, now, lease, token)
            .await
    }

    async fn heartbeat_run(
        &self,
        run: RunId,
        runners: &[RegistrationId],
        now: i64,
        lease: i64,
    ) -> Result<Heartbeat, JobQueueError> {
        self.0.heartbeat_run(run, runners, now, lease).await
    }

    async fn held_run(&self, run: RunId, runners: &[RegistrationId]) -> Result<Run, JobQueueError> {
        self.0.held_run(run, runners).await
    }

    async fn begin_report(
        &self,
        run: RunId,
        runners: &[RegistrationId],
        now: i64,
        lease: i64,
        reporter: Reporter,
    ) -> Result<Run, JobQueueError> {
        self.0
            .begin_report(run, runners, now, lease, reporter)
            .await
    }

    async fn token_claim(&self, job: JobId, now: i64) -> Result<Option<TokenClaim>, JobQueueError> {
        self.0.token_claim(job, now).await
    }

    async fn attend(
        &self,
        registrations: &[RegistrationId],
        instance: &InstanceName,
        now: i64,
    ) -> Result<(), JobQueueError> {
        self.0.attend(registrations, instance, now).await
    }

    async fn touch(
        &self,
        job: JobId,
        registrations: &[RegistrationId],
        now: i64,
    ) -> Result<(), JobQueueError> {
        self.0.touch(job, registrations, now).await
    }

    async fn instances(
        &self,
        registrations: &[RegistrationId],
    ) -> Result<Vec<InstanceRecord>, JobQueueError> {
        self.0.instances(registrations).await
    }

    async fn release(
        &self,
        job: JobId,
        runners: &[RegistrationId],
        now: i64,
    ) -> Result<(), JobQueueError> {
        self.0.release(job, runners, now).await
    }

    async fn held_among(
        &self,
        jobs: &[JobId],
        organisations: &[OrganisationName],
    ) -> Result<Vec<JobId>, JobQueueError> {
        self.0.held_among(jobs, organisations).await
    }

    async fn complete_run(
        &self,
        run: RunId,
        runners: &[RegistrationId],
        result: RunResult,
    ) -> Result<Run, JobQueueError> {
        self.0.complete_run(run, runners, result).await
    }

    async fn expire_runs(&self, now: i64) -> Result<(), JobQueueError> {
        self.0.expire_runs(now).await
    }

    async fn expire(&self, now: i64) -> Result<Vec<Job>, JobQueueError> {
        self.0.expire(now).await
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
    let log = Arc::new(FailsMainSwap(harness.log.clone()));
    let queue = Arc::new(RecordRefusingQueue(harness.queue.clone()));
    let checks = Arc::new(PostLandChecks::new(
        PostLandChecksAdapters {
            objects: harness.objects.clone(),
            derived: harness.derived.clone(),
            log: log.clone(),
            directory: harness.directory.clone(),
            queue: queue.clone(),
            definitions: harness.definitions.clone(),
            owed: harness.owed.clone(),
        },
        LandingAttempts::default(),
    ));
    let service = JobsService::new(
        JobsAdapters {
            registry: harness.registry.clone(),
            queue,
            cache_refs: harness.cache_refs.clone(),
            objects: harness.objects.clone(),
            incoming: harness.objects.clone(),
            holds: harness.holds.clone(),
            derived: harness.derived.clone(),
            log,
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
        RevertError::Land(LandError::Log(ChangesetLogError::Backend(
            LOG_DOWN.to_owned()
        )))
    );
    assert_eq!(
        *recording,
        JobQueueError::Backend(RECORDING_DOWN.to_owned())
    );
    assert_eq!(repo.main().await, Some(bad));
}
