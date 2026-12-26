//! Jobs, as a registered runner sees them: claimed, kept alive and reported.

use std::fmt;

use crate::domain::checks::job::{Heartbeat, JobId, JobResult, Produced};
use crate::domain::checks::pool::{Isolation, RunnerStatement};
use crate::domain::checks::run::{RunId, RunReport};
use crate::domain::organisation::principal::Caller;
use crate::domain::store::encoding::{DecodeError, EncodeError};
use crate::domain::store::path::{Path, PathError};
use crate::domain::store::tree::DeriveError;
use crate::port::driven::checks::cache_refs::CacheRefsError;
use crate::port::driven::checks::check_planning::CheckPlanningError;
use crate::port::driven::checks::job_queue::JobQueueError;
use crate::port::driven::checks::runner_registry::RunnerRegistryError;
use crate::port::driven::index::derived_data::DerivedDataError;
use crate::port::driven::ledger::changeset_log::ChangesetLogError;
use crate::port::driven::organisation::principal_directory::PrincipalDirectoryError;
use crate::port::driven::store::object_store::ObjectStoreError;
use crate::port::driven::workspaces::draft_store::DraftStoreError;
pub use crate::port::driving::checks::job_files::{Claimed, ClaimedCache, ClaimedFile, ClaimedRun};
use crate::port::driving::checks::revert::RevertError;
use crate::port::driving::organisation::AccessError;
use crate::port::driving::store::upload::UploadsError;
pub use crate::port::driving::store::upload::{Upload, UploadAnswer};

/// What a registered runner asks of the application. Each operation is refused with
/// [`JobsError::Acting`] where a bot acts for the caller, since no scope names a runner's calls
/// (ADR 0102), and with [`JobsError::NotRegistered`] where the caller is not registered as a
/// runner. Each takes `now`,
/// in seconds since 1970-01-01T00:00:00Z.
#[async_trait::async_trait]
pub trait Jobs: Send + Sync {
    /// Takes the oldest queued job the caller's registrations match, or `None` where none is
    /// queued. The caller holds it for the service's lease, and keeps it by heartbeating.
    ///
    /// # Errors
    ///
    /// [`JobsError::NotRegistered`] where the caller is not registered as a runner.
    async fn claim(&self, caller: &Caller, now: i64) -> Result<Option<Claimed>, JobsError> {
        self.claim_as(caller, &RunnerStatement::default(), now)
            .await
    }

    /// [`Jobs::claim`] by a runner that states `runner`: only the registrations whose pool takes
    /// its isolation claim, and its instance is recorded as heard from.
    ///
    /// # Errors
    ///
    /// [`JobsError::NotRegistered`] where the caller is not registered as a runner, and
    /// [`JobsError::BelowIsolation`] where every pool it is registered in asks for a stronger
    /// isolation than `runner` states.
    async fn claim_as(
        &self,
        caller: &Caller,
        runner: &RunnerStatement,
        now: i64,
    ) -> Result<Option<Claimed>, JobsError>;

    /// Takes the oldest queued run the caller's registrations may take, or `None` where none is
    /// queued. The caller holds it for the service's lease, and keeps it by heartbeating.
    ///
    /// # Errors
    ///
    /// [`JobsError::NotRegistered`] where the caller is not registered as a runner.
    async fn claim_run(&self, caller: &Caller, now: i64) -> Result<Option<ClaimedRun>, JobsError> {
        self.claim_run_as(caller, &RunnerStatement::default(), now)
            .await
    }

    /// [`Jobs::claim_run`] by a runner that states `runner`.
    ///
    /// # Errors
    ///
    /// As [`Jobs::claim_as`].
    async fn claim_run_as(
        &self,
        caller: &Caller,
        runner: &RunnerStatement,
        now: i64,
    ) -> Result<Option<ClaimedRun>, JobsError>;

    /// Extends the lease on `job`, which is a check's job or a run, which the caller holds, or
    /// tells it to stop.
    ///
    /// # Errors
    ///
    /// [`JobsError::Queue`] with [`JobQueueError::NotFound`] where the caller does not hold `job`.
    async fn heartbeat(
        &self,
        caller: &Caller,
        job: JobId,
        now: i64,
    ) -> Result<Heartbeat, JobsError>;

    /// Ends `job`, which the caller holds, as `result` says, with the files it left, which the
    /// caller has uploaded. A pass records the tree of the files under the check's `outputs`, and
    /// may advance the cache refs and move `last-green`. A pass whose files are not all in the
    /// object store ends as a failure.
    ///
    /// # Errors
    ///
    /// [`JobsError::Queue`] with [`JobQueueError::NotFound`] where the caller does not hold `job`.
    async fn report(
        &self,
        caller: &Caller,
        job: JobId,
        result: JobResult,
        produced: Produced,
        now: i64,
    ) -> Result<(), JobsError>;

    /// Gives `job`, a check's job or a run the caller holds, back to the queue unchanged, to be
    /// claimed again at once. Its job token is refused from then on.
    ///
    /// # Errors
    ///
    /// [`JobsError::Queue`] with [`JobQueueError::NotFound`] where the caller does not hold `job`.
    async fn release(&self, caller: &Caller, job: JobId, now: i64) -> Result<(), JobsError>;

    /// Those of `jobs`, check jobs or runs of the organisations the caller is a runner of, which
    /// some runner holds. A runner removes the environments it finds of the others (ADR 0080).
    ///
    /// # Errors
    ///
    /// [`JobsError::NotRegistered`] where the caller is not registered as a runner.
    async fn held(
        &self,
        caller: &Caller,
        jobs: Vec<JobId>,
        now: i64,
    ) -> Result<Vec<JobId>, JobsError>;

    /// Ends the run `run`, which the caller holds, as `report` says, whose files the caller has
    /// uploaded. Records the output tree of the files under the run's outputs and cache paths and
    /// writes the run's changes back to its workspace as ADR 0051 says; after a command that
    /// exited, moves the workspace's cache refs. A report that names a file the object store lacks
    /// ends the run as an executor failure. A run that was cancelled or timed out takes one
    /// report, which records its streams, object counts and output tree and writes nothing.
    ///
    /// # Errors
    ///
    /// [`JobsError::Queue`] with [`JobQueueError::NotFound`] where the caller does not hold `run`;
    /// [`JobsError::WrongKind`] where the caller holds a check's job of that number;
    /// [`JobsError::UnboundChanges`] where the report changes a path the run was neither sent nor
    /// allowed to add, or one under its cache paths; the run is then not ended.
    async fn report_run(
        &self,
        caller: &Caller,
        run: RunId,
        report: RunReport,
        now: i64,
    ) -> Result<(), JobsError>;
}

/// Why a runner's call was refused or failed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum JobsError {
    /// A bot acts for the caller. No scope names a runner's calls, so a bot's token takes no job
    /// and reports none, as it administers no members (ADR 0102).
    Acting,
    /// The caller is not registered as a runner.
    NotRegistered,
    /// The runner states a weaker isolation than every pool it is registered in asks for.
    BelowIsolation(Isolation),
    /// The job token is not the one of a claim that still holds the job.
    TokenRefused,
    /// A job's report names an object the job neither holds by an accepted upload nor was sent,
    /// or one the store does not hold; the job is not ended.
    Unstored,
    /// Uploads were not granted or accepted.
    Uploads(UploadsError),
    /// No random bytes were to be had for a job token.
    Entropy,
    /// The job queue refused or failed.
    Queue(JobQueueError),
    /// The check planning refused or failed.
    Planning(CheckPlanningError),
    /// The cache refs failed.
    CacheRefs(CacheRefsError),
    /// The runner registry failed.
    Registry(RunnerRegistryError),
    /// The object store failed.
    Objects(ObjectStoreError),
    /// Derived data failed.
    Derived(DerivedDataError),
    /// The changeset log failed.
    Log(ChangesetLogError),
    /// A file of the tree has no valid path, which the tree's derivation rules out.
    Path(PathError),
    /// A blocking check ended in failure and its changeset was not reverted.
    Revert(RevertError),
    /// A run's workspace could not be read, or the principal's access could not be decided.
    Access(AccessError),
    /// The draft store failed.
    Drafts(DraftStoreError),
    /// The principal directory could not name the identity a run's principal is decided by.
    Principals(PrincipalDirectoryError),
    /// The caller reported a run's result for a check's job, or a check's result for a run.
    WrongKind(JobId),
    /// A run's report names changes to paths the run was neither sent nor allowed to add, or under
    /// one of its cache paths.
    UnboundChanges(Vec<Path>),
    /// A job that is not trusted asked for what only a trusted job is given: one whose changeset
    /// has not landed on `main` and whose ref is no release ref, such as a run's (ADR 0095).
    Untrusted(JobId),
    /// The repository's job secrets could not be read or opened; carries a description that
    /// names no value.
    Secrets(String),
    /// No job identity token is issued, since no key signs them (ADR 0094).
    NoIdentityTokens,
    /// A run's job asked for an identity token, which only a check's job is given (ADR 0094).
    NotACheck(JobId),
    /// The job's check is in a folder whose name is not UTF-8, so its identity token could not
    /// name it apart from a check of another folder (ADR 0122).
    FolderNotText(JobId),
    /// The job's identity token could not be signed; carries a description that names no key
    /// material.
    IdentityToken(String),
}

impl fmt::Display for JobsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Acting => f.write_str("a bot does not act as a runner"),
            Self::NotRegistered => f.write_str("the caller is not a registered runner"),
            Self::BelowIsolation(isolation) => write!(
                f,
                "the caller's pools ask for a stronger isolation than {}",
                isolation.as_str()
            ),
            Self::TokenRefused => f.write_str("the job token is refused"),
            Self::Unstored => {
                f.write_str("the report names an object the job neither holds nor was sent")
            }
            Self::Uploads(error) => write!(f, "{error}"),
            Self::Entropy => f.write_str("no random bytes were to be had for a job token"),
            Self::Queue(error) => write!(f, "{error}"),
            Self::Planning(error) => write!(f, "{error}"),
            Self::CacheRefs(error) => write!(f, "{error}"),
            Self::Registry(error) => write!(f, "{error}"),
            Self::Objects(error) => write!(f, "{error}"),
            Self::Derived(error) => write!(f, "{error}"),
            Self::Log(error) => write!(f, "{error}"),
            Self::Path(error) => write!(f, "{error}"),
            Self::Revert(error) => write!(f, "{error}"),
            Self::Access(error) => write!(f, "{error}"),
            Self::Drafts(error) => write!(f, "{error}"),
            Self::Principals(error) => write!(f, "{error}"),
            Self::WrongKind(job) => write!(f, "the report does not fit the kind of job {job}"),
            Self::Untrusted(job) => write!(f, "job {job} is not trusted, so it is given no secret"),
            Self::Secrets(description) => write!(f, "{description}"),
            Self::NoIdentityTokens => f.write_str("no job identity token is issued here"),
            Self::NotACheck(job) => write!(
                f,
                "job {job} is a run's, and only a check's job is given an identity token"
            ),
            Self::FolderNotText(job) => write!(
                f,
                "job {job}'s check is in a folder whose name is not UTF-8, so no identity token \
                 can name it"
            ),
            Self::IdentityToken(description) => write!(f, "{description}"),
            Self::UnboundChanges(paths) => write!(
                f,
                "the report changes paths the run was not sent or allowed to add: {}",
                paths
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

impl std::error::Error for JobsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BelowIsolation(_)
            | Self::Acting
            | Self::NotRegistered
            | Self::TokenRefused
            | Self::Unstored
            | Self::Entropy
            | Self::WrongKind(_)
            | Self::Untrusted(_)
            | Self::Secrets(_)
            | Self::NoIdentityTokens
            | Self::NotACheck(_)
            | Self::FolderNotText(_)
            | Self::IdentityToken(_)
            | Self::UnboundChanges(_) => None,
            Self::Queue(error) => Some(error),
            Self::Planning(error) => Some(error),
            Self::CacheRefs(error) => Some(error),
            Self::Registry(error) => Some(error),
            Self::Objects(error) => Some(error),
            Self::Derived(error) => Some(error),
            Self::Log(error) => Some(error),
            Self::Path(error) => Some(error),
            Self::Revert(error) => Some(error),
            Self::Access(error) => Some(error),
            Self::Drafts(error) => Some(error),
            Self::Principals(error) => Some(error),
            Self::Uploads(error) => Some(error),
        }
    }
}

impl From<UploadsError> for JobsError {
    fn from(error: UploadsError) -> Self {
        Self::Uploads(error)
    }
}

impl From<JobQueueError> for JobsError {
    fn from(error: JobQueueError) -> Self {
        Self::Queue(error)
    }
}

impl From<CheckPlanningError> for JobsError {
    fn from(error: CheckPlanningError) -> Self {
        Self::Planning(error)
    }
}

impl From<CacheRefsError> for JobsError {
    fn from(error: CacheRefsError) -> Self {
        Self::CacheRefs(error)
    }
}

impl From<RunnerRegistryError> for JobsError {
    fn from(error: RunnerRegistryError) -> Self {
        Self::Registry(error)
    }
}

impl From<ObjectStoreError> for JobsError {
    fn from(error: ObjectStoreError) -> Self {
        Self::Objects(error)
    }
}

impl From<DerivedDataError> for JobsError {
    fn from(error: DerivedDataError) -> Self {
        Self::Derived(error)
    }
}

impl From<ChangesetLogError> for JobsError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}

impl From<PathError> for JobsError {
    fn from(error: PathError) -> Self {
        Self::Path(error)
    }
}

/// A stored tree of outputs or of a cache that is not a tree is a fault of the object store.
impl From<DecodeError> for JobsError {
    fn from(error: DecodeError) -> Self {
        Self::Objects(ObjectStoreError::Backend(error.to_string()))
    }
}

/// A tree of outputs or of a cache that has no encoding is a fault of the derived data it is
/// recorded with.
impl From<EncodeError> for JobsError {
    fn from(error: EncodeError) -> Self {
        Self::Derived(DerivedDataError::Backend(error.to_string()))
    }
}

/// The files a job left that do not make a tree are a fault of the derived data they are
/// recorded with.
impl From<DeriveError> for JobsError {
    fn from(error: DeriveError) -> Self {
        Self::Derived(DerivedDataError::Backend(error.to_string()))
    }
}

impl From<AccessError> for JobsError {
    fn from(error: AccessError) -> Self {
        Self::Access(error)
    }
}

impl From<DraftStoreError> for JobsError {
    fn from(error: DraftStoreError) -> Self {
        Self::Drafts(error)
    }
}

impl From<RevertError> for JobsError {
    fn from(error: RevertError) -> Self {
        Self::Revert(error)
    }
}

impl From<PrincipalDirectoryError> for JobsError {
    fn from(error: PrincipalDirectoryError) -> Self {
        Self::Principals(error)
    }
}
