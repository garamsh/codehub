//! The job queue: the jobs of landed changesets, handed to runners one at a time (ADR 0034).
//!
//! Every operation that depends on time takes `now` in seconds since 1970-01-01T00:00:00Z. The
//! queue never reads a clock, and it never moves a job on its own: a lapsed lease or a passed
//! deadline is acted on where [`JobQueue::expire`] is called.

use std::fmt;

use crate::domain::access::principal::PrincipalId;
use crate::domain::checks::check::CheckKey;
use crate::domain::checks::job::{Heartbeat, Job, JobId, JobResult, NewJob, Resolution};
use crate::domain::checks::job_token::JobTokenHash;
use crate::domain::checks::pool::{InstanceName, InstanceRecord, RunnerStatement};
use crate::domain::checks::run::{NewRun, Run, RunId, RunResult};
use crate::domain::checks::runner::RegistrationId;
use crate::domain::source::address::Address;
use crate::domain::source::draft::Instance;
use crate::domain::source::file::File;
use crate::domain::source::revert::Revert;
use crate::domain::tenancy::name::{DraftName, OrganisationName};
use crate::domain::tenancy::repository::RepositoryId;

/// Which of the two kinds of job a number names.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobKind {
    /// A check's job.
    Check {
        /// How many times a runner has claimed it, this claim included (ADR 0094).
        attempt: u32,
    },
    /// A run's job.
    Run,
}

/// The claim a job token may speak for.
#[derive(Clone, Copy, Debug)]
pub struct TokenClaim {
    /// The kind of the job.
    pub kind: JobKind,
    /// The registration that holds it.
    pub runner: RegistrationId,
    /// The hash of the token the claim issued.
    pub token: JobTokenHash,
}

/// Who ends a job.
#[derive(Clone, Copy, Debug)]
pub enum Reporter {
    /// The runner that holds it.
    Runner,
    /// The job's own agent, with the token of this hash: only the claim that issued the token is
    /// ended, and heartbeats then answer [`Heartbeat::Ended`].
    Job(JobTokenHash),
}

/// Holds the jobs.
#[async_trait::async_trait]
pub trait JobQueue: Send + Sync {
    /// Records `jobs` as waiting, for [`JobQueue::resolve`] to queue, and returns their identifiers
    /// in the order given. Identifiers grow with the order recorded. A waiting job is not claimed.
    ///
    /// A job is unique by its repository, changeset and check, the check by folder and name:
    /// where one is held already it is left as it is, and its identifier is returned.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::Backend`] where the queue fails; no job is then queued.
    async fn queue(&self, jobs: Vec<NewJob>) -> Result<Vec<JobId>, JobQueueError>;

    /// Settles the waiting `job` as `resolution` says: queued for a runner under its key, passed
    /// from the cache with the output tree of the run that passed, or skipped. Returns whether it
    /// did; `false` where `job` is no longer waiting, which leaves it as it is.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::NotFound`] where there is no such job.
    async fn resolve(&self, job: JobId, resolution: Resolution) -> Result<bool, JobQueueError>;

    /// The output tree of a run in `repository` that passed with `key`; `None` where none did.
    /// Only a run that passed answers: a failed, timed-out or cancelled run is never cached, and
    /// neither is a result taken from the cache, which stands for the run it took it from.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::Backend`] where the queue fails.
    async fn passed_with_key(
        &self,
        repository: RepositoryId,
        key: CheckKey,
    ) -> Result<Option<Address>, JobQueueError>;

    /// Records `job` as failed without running it, with `output` as what it says, and returns it
    /// as recorded.
    ///
    /// Where the check already has a job in the changeset, that job is returned unchanged.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::Backend`] where the queue fails.
    async fn record_failed(&self, job: NewJob, output: Vec<u8>) -> Result<Job, JobQueueError>;

    /// Gives the oldest queued job that one of `registrations` matches, and that its last
    /// [`JobQueue::release`] does not hold back at `now`, to that registration for `lease` seconds
    /// from `now`, and returns it as running. Its deadline is its check's timeout from `now`. `None`
    /// where no queued job matches. `token` and the instance `runner` names are recorded with the
    /// claim in place of any earlier ones.
    ///
    /// The registrations and their pools count as they are when the job is taken: one that was
    /// removed, or whose pool asks more isolation than `runner` states, matches nothing.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::Backend`] where the queue fails.
    async fn claim(
        &self,
        registrations: &[RegistrationId],
        runner: &RunnerStatement,
        now: i64,
        lease: i64,
        token: JobTokenHash,
    ) -> Result<Option<Job>, JobQueueError>;

    /// Extends the lease on `job` to `lease` seconds from `now`, where it runs under one of
    /// `runners`. Where an administrator cancelled the job or it timed out while one of `runners`
    /// held it, or where the job is running and its deadline has passed, answers that the runner is
    /// to stop; a passed deadline is answered as timed out whether or not [`JobQueue::expire`] has
    /// acted on it, and extends nothing.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::NotFound`] where `job` is not running, cancelled or timed out under one of
    /// `runners`. A job its own agent reported answers [`Heartbeat::Ended`].
    async fn heartbeat(
        &self,
        job: JobId,
        runners: &[RegistrationId],
        now: i64,
        lease: i64,
    ) -> Result<Heartbeat, JobQueueError>;

    /// `job`, where it runs under one of `runners`.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::NotFound`] where `job` is not running under one of `runners`.
    async fn running(&self, job: JobId, runners: &[RegistrationId]) -> Result<Job, JobQueueError>;

    /// Ends `job` as `result` says, where it runs under one of `runners`, and returns it as it
    /// now stands. `output_tree` is recorded with it.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::NotFound`] where `job` is not running under one of `runners`, or, for a
    /// [`Reporter::Job`], not under the claim that issued its token.
    async fn complete(
        &self,
        job: JobId,
        runners: &[RegistrationId],
        result: JobResult,
        output_tree: Address,
        reporter: Reporter,
    ) -> Result<Job, JobQueueError>;

    /// Cancels the waiting, queued or running `job` of `organisation` and returns it as it now stands.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::NotFound`] where `organisation` has no such job, and
    /// [`JobQueueError::Finished`] where the job has ended.
    async fn cancel(
        &self,
        organisation: &OrganisationName,
        job: JobId,
    ) -> Result<Job, JobQueueError>;

    /// Reserves the revert of the changeset `job` belongs to, for `job`. Of all the jobs of one
    /// changeset, however many ask at once, exactly one is answered `true`; the others are
    /// answered `false`. A reservation is never released, so a revert that failed after it is not
    /// tried again.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::NotFound`] where there is no such job.
    async fn reserve_revert(&self, job: JobId) -> Result<bool, JobQueueError>;

    /// Records `revert` with the result of `job` and returns the job as it now stands, which
    /// completes the reservation of the revert. A later record for the same job replaces the
    /// earlier one.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::NotFound`] where there is no such job.
    async fn record_revert(&self, job: JobId, revert: Revert) -> Result<Job, JobQueueError>;

    /// The jobs of `changeset` in `repository`, oldest first.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::Backend`] where the queue fails.
    async fn of_changeset(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<Vec<Job>, JobQueueError>;

    /// Records `run` as queued for a runner and returns it as recorded. Its identifier comes from
    /// the sequence the jobs are numbered by.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::Backend`] where the queue fails; no run is then queued.
    async fn queue_run(&self, run: NewRun) -> Result<Run, JobQueueError>;

    /// The run `run`.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::NotFound`] where there is no such run.
    async fn run(&self, run: RunId) -> Result<Run, JobQueueError>;

    /// Ends the run `run` as cancelled and returns it.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::NotFound`] where there is no such run; [`JobQueueError::Finished`] where
    /// it has ended or its runner has reported it and the server is writing it back.
    async fn cancel_run(&self, run: RunId) -> Result<Run, JobQueueError>;

    /// The ended run with the highest identifier of `principal`'s opening `instance` of the
    /// workspace `draft` in `repository`; `None` where none has.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::Backend`] where the queue fails.
    async fn latest_run(
        &self,
        repository: RepositoryId,
        principal: PrincipalId,
        draft: &DraftName,
        instance: Instance,
    ) -> Result<Option<Run>, JobQueueError>;

    /// The identifiers, ascending, of the runs of `principal`'s opening `instance` of the
    /// workspace `draft` in `repository` that have not ended.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::Backend`] where the queue fails.
    async fn open_runs(
        &self,
        repository: RepositoryId,
        principal: PrincipalId,
        draft: &DraftName,
        instance: Instance,
    ) -> Result<Vec<RunId>, JobQueueError>;

    /// Takes the queued run with the lowest identifier that one of `registrations` may take, as
    /// [`Registration::takes_run`](crate::domain::checks::runner::Registration::takes_run) says, and holds it for the first such registration for `lease`
    /// seconds from `now`. Its deadline is its timeout from `now`. `None` where none is queued.
    /// `token` and the instance `runner` names are recorded with the claim, and the registrations
    /// and their pools count, as in [`JobQueue::claim`].
    ///
    /// # Errors
    ///
    /// [`JobQueueError::Backend`] where the queue fails.
    async fn claim_run(
        &self,
        registrations: &[RegistrationId],
        runner: &RunnerStatement,
        now: i64,
        lease: i64,
        token: JobTokenHash,
    ) -> Result<Option<Run>, JobQueueError>;

    /// Extends the lease on `run` to `lease` seconds from `now`, where it runs under one of
    /// `runners`, as [`JobQueue::heartbeat`] does for a job: a run its principal cancelled, one
    /// that timed out while one of `runners` held it, and a running one whose deadline has passed
    /// answer that the runner is to stop.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::NotFound`] where `run` is not running, cancelled or timed out under one of
    /// `runners`.
    async fn heartbeat_run(
        &self,
        run: RunId,
        runners: &[RegistrationId],
        now: i64,
        lease: i64,
    ) -> Result<Heartbeat, JobQueueError>;

    /// The run `run`, where one of `runners` holds it and may still upload files and report: it
    /// runs, or it was cancelled or timed out and has taken no report yet.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::NotFound`] where `run` is not held so by one of `runners`.
    async fn held_run(&self, run: RunId, runners: &[RegistrationId]) -> Result<Run, JobQueueError>;

    /// Moves `run` from running, where one of `runners` holds it, to reporting, with a deadline
    /// `lease` seconds from `now`, and returns it. From then on its principal cannot cancel it and
    /// expiry leaves it alone until that deadline.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::NotFound`] where `run` is not running under one of `runners`, or, for a
    /// [`Reporter::Job`], not under the claim that issued its token.
    async fn begin_report(
        &self,
        run: RunId,
        runners: &[RegistrationId],
        now: i64,
        lease: i64,
        reporter: Reporter,
    ) -> Result<Run, JobQueueError>;

    /// Ends `run` as `result` says, where one of `runners` holds it, and returns it as it now
    /// stands. A reporting run becomes finished. A run that was cancelled or timed out keeps that
    /// state and takes `result` as what the runner reported of it, once.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::NotFound`] where `run` is neither reporting nor stopped without a report
    /// under one of `runners`.
    async fn complete_run(
        &self,
        run: RunId,
        runners: &[RegistrationId],
        result: RunResult,
    ) -> Result<Run, JobQueueError>;

    /// Acts on time having passed to `now`, as [`JobQueue::expire`] does for jobs: a running run
    /// past its deadline times out, one whose lease lapsed before its deadline returns to the
    /// queue with no runner, and a reporting one past its deadline finishes as failed in the
    /// executor, with nothing written.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::Backend`] where the queue fails.
    async fn expire_runs(&self, now: i64) -> Result<(), JobQueueError>;

    /// The claim of the job or run `job` that a job token may speak for at `now`: it is running,
    /// and neither its lease nor its deadline has passed, whether or not [`JobQueue::expire`] has
    /// acted on them. `None` otherwise.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::Backend`] where the queue fails.
    async fn token_claim(&self, job: JobId, now: i64) -> Result<Option<TokenClaim>, JobQueueError>;

    /// Records that the instance `instance` of each of `registrations` was heard from at `now`.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::Backend`] where the queue fails.
    async fn attend(
        &self,
        registrations: &[RegistrationId],
        instance: &InstanceName,
        now: i64,
    ) -> Result<(), JobQueueError>;

    /// Records that the instance holding `job` for one of `registrations` was heard from at
    /// `now`; nothing where the claim named no instance.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::Backend`] where the queue fails.
    async fn touch(
        &self,
        job: JobId,
        registrations: &[RegistrationId],
        now: i64,
    ) -> Result<(), JobQueueError>;

    /// The instances of `registrations`, by registration then name, each with the jobs it holds.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::Backend`] where the queue fails.
    async fn instances(
        &self,
        registrations: &[RegistrationId],
    ) -> Result<Vec<InstanceRecord>, JobQueueError>;

    /// Gives the running job or run `job` back to the queue, unchanged and with no runner, where
    /// one of `runners` holds it. A job, not a run, is then not claimed before `now` and the
    /// [`release_wait`](crate::domain::checks::job::release_wait) of the times it has been given
    /// back, this one included.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::NotFound`] where `job` is not running under one of `runners`.
    async fn release(
        &self,
        job: JobId,
        runners: &[RegistrationId],
        now: i64,
    ) -> Result<(), JobQueueError>;

    /// Those of `jobs` that are jobs or runs of one of `organisations` which a runner holds: running,
    /// or a run being written back.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::Backend`] where the queue fails.
    async fn held_among(
        &self,
        jobs: &[JobId],
        organisations: &[OrganisationName],
    ) -> Result<Vec<JobId>, JobQueueError>;

    /// Acts on time having passed to `now`. A running job past its deadline times out, and a
    /// running job whose lease lapsed before its deadline returns to the queue with no runner.
    /// Returns the jobs that timed out.
    ///
    /// # Errors
    ///
    /// [`JobQueueError::Backend`] where the queue fails.
    async fn expire(&self, now: i64) -> Result<Vec<Job>, JobQueueError>;

    /// What `repository`'s jobs and runs reference in the object store, which a collection sweep
    /// keeps (ADR 0083).
    ///
    /// # Errors
    ///
    /// [`JobQueueError::Backend`] where the queue fails.
    async fn referenced(&self, repository: RepositoryId) -> Result<Referenced, JobQueueError>;
}

/// What a repository's jobs and runs reference in the object store.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Referenced {
    /// Trees in the object store: the jobs' and runs' output trees, and the cache trees runs
    /// started with.
    pub trees: Vec<Address>,
    /// Files: what runs were sent and what they changed.
    pub files: Vec<File>,
    /// Single objects: the runs' standard output and standard error.
    pub objects: Vec<Address>,
}

/// Why the job queue refused or did not answer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum JobQueueError {
    /// There is no such job for the caller.
    NotFound(JobId),
    /// The job has ended and cannot be cancelled.
    Finished(JobId),
    /// The queue's backend failed; carries a description.
    Backend(String),
}

impl fmt::Display for JobQueueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "no job {id}"),
            Self::Finished(id) => write!(f, "job {id} has ended"),
            Self::Backend(description) => write!(f, "job queue failed: {description}"),
        }
    }
}

impl std::error::Error for JobQueueError {}
