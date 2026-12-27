//! Checks, as a reader of a repository sees them: the jobs of a changeset, its refs, cancelling a
//! job, and the plan of a draft.
//!
//! The other checks driving ports are declared below it.

pub mod job_api;
pub mod job_files;
pub mod jobs;
pub mod revert;
pub mod runners;
pub mod runs;
pub mod secrets;

use std::fmt;

use crate::domain::checks::check::{CheckId, Pattern};
use crate::domain::checks::job::{Job, JobId};
use crate::domain::checks::summary::ChecksSummary;
use crate::domain::ledger::proposal::ProposalName;
use crate::domain::organisation::name::DraftName;
use crate::domain::organisation::principal::Caller;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::port::driven::checks::check_planning::CheckPlanningError;
use crate::port::driven::checks::check_positions::CheckPositionsError;
use crate::port::driven::checks::job_queue::JobQueueError;
use crate::port::driven::checks::owed_checks::OwedChecksError;
use crate::port::driven::index::derived_data::DerivedDataError;
use crate::port::driven::ledger::changeset_log::{ChangesetLogError, Ref};
use crate::port::driven::store::object_store::ObjectStoreError;
use crate::port::driven::workspaces::draft_store::DraftStoreError;
use crate::port::driving::checks::revert::RevertError;
use crate::port::driving::organisation::AccessError;
use crate::port::driving::workspaces::source_control::LandError;

/// The checks of a changeset, as one reader of its repository sees them.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ChangesetChecks {
    /// `false` while `changeset` is on `main` and its checks are still to be queued, so that
    /// `jobs` is not yet all of them. It is the same for every reader of the repository.
    pub planned: bool,
    /// The jobs the reader may see, oldest first.
    pub jobs: Vec<Job>,
}

/// What the outside asks of a repository's checks.
#[async_trait::async_trait]
pub trait Checks: Send + Sync {
    /// The jobs of `changeset` in `repository`, oldest first, as they stand at `now` in seconds
    /// since 1970-01-01T00:00:00Z.
    ///
    /// # Errors
    ///
    /// [`ChecksError::Access`] where `repository` does not exist or `caller` holds no read on it.
    async fn jobs_of(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        changeset: Address,
        now: i64,
    ) -> Result<Vec<Job>, ChecksError>;

    /// The jobs of `changeset`, as [`Checks::jobs_of`] lists them, and whether they are all it
    /// will have.
    ///
    /// # Errors
    ///
    /// As [`Checks::jobs_of`].
    async fn checks_of(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        changeset: Address,
        now: i64,
    ) -> Result<ChangesetChecks, ChecksError>;

    /// Where the checks of each of `changesets` in `repository` stand together, in order, as they
    /// stand at `now` in seconds since 1970-01-01T00:00:00Z. The state is told to every reader of
    /// the repository, whichever checks it may read (ADR 0112).
    ///
    /// # Errors
    ///
    /// [`ChecksError::Access`] where `repository` does not exist or `caller` holds no read on it.
    async fn summaries(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        changesets: &[Address],
        now: i64,
    ) -> Result<Vec<ChecksSummary>, ChecksError>;

    /// The changeset the ref `name` points at; `None` where it is not set.
    ///
    /// # Errors
    ///
    /// [`ChecksError::Access`] where `repository` does not exist or `caller` holds no read on it,
    /// or, for a folder's `last-green`, no `read` on that folder.
    async fn reference(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        name: Ref,
    ) -> Result<Option<Address>, ChecksError>;

    /// Cancels `job` of `repository`, queued or running, and returns it as it now stands.
    ///
    /// # Errors
    ///
    /// [`ChecksError::Access`] where `caller` may not read `repository` or may not administer the
    /// runners of its organisation, and [`ChecksError::Queue`] with [`JobQueueError::NotFound`]
    /// where the organisation has no such job, or [`JobQueueError::Finished`] where it has
    /// ended.
    async fn cancel(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        job: JobId,
    ) -> Result<Job, ChecksError>;

    /// The plan of the proposal `proposal`, of the changes to the paths `caller` may read and no
    /// other; what would become of a check is told only where `caller` may read its whole scope.
    ///
    /// # Errors
    ///
    /// As [`Checks::plan`], with [`PlanError::MissingProposal`] where there is no such proposal.
    async fn proposal_plan(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        proposal: &ProposalName,
    ) -> Result<Plan, ChecksError>;

    /// The plan of the caller's draft `draft` in `repository`: every check its tree would define,
    /// in `needs` order, each either run or taken from the cache, with keys computed against the
    /// tree as if the draft landed now.
    ///
    /// # Errors
    ///
    /// [`ChecksError::Access`] where `repository` does not exist or `caller` holds no read on it,
    /// and [`ChecksError::Plan`] where the caller holds no such draft, the draft conflicts with
    /// `main`, or the definitions it would land cannot be read.
    async fn plan(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
    ) -> Result<Plan, ChecksError>;
}

/// What landing a draft now would do about each check, in `needs` order.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Plan {
    /// The checks; a check comes after every check it needs.
    pub checks: Vec<PlannedCheck>,
}

/// One check of a [`Plan`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PlannedCheck {
    /// The check.
    pub check: CheckId,
    /// Whether a failure would revert the landing.
    pub blocking: bool,
    /// The patterns that select the files the check reads.
    pub inputs: Vec<Pattern>,
    /// What would become of the check.
    pub outcome: PlanOutcome,
}

/// What would become of a check.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PlanOutcome {
    /// A run of the check's key has passed; the check takes that result.
    Cached,
    /// Not told: the caller may not read the whole of what the check reads. Only a proposal's
    /// plan answers this.
    Withheld,
    /// The check would run, for each of these reasons.
    Run(Vec<RunReason>),
}

/// Why a check would run.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum RunReason {
    /// The draft changes a file the check reads.
    InputsChanged,
    /// A check it needs would run, so its key is not known until that one has run.
    NeedRuns(CheckId),
    /// Its key is known and no run of it has passed.
    NoPassedRun,
}

/// Why a draft's plan was not made.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PlanError {
    /// Rebasing the draft onto `main` failed, for a conflict or for a port.
    Rebase(LandError),
    /// The draft store holds no such draft, or failed.
    Drafts(DraftStoreError),
    /// The repository has no proposal of this name.
    MissingProposal(ProposalName),
    /// Derived data failed.
    Derived(DerivedDataError),
    /// The object store failed.
    Objects(ObjectStoreError),
    /// The check planning failed.
    Planning(CheckPlanningError),
    /// The changeset log failed.
    Log(ChangesetLogError),
    /// The definitions the draft would land cannot be read: the file that declares them is not
    /// readable, or its checks name each other wrongly.
    Definitions {
        /// The file at fault, from the repository root.
        file: String,
        /// What is wrong with it.
        reason: String,
    },
    /// The definitions the draft would land cannot be read, and the file at fault is one the
    /// caller may not read, so it is not named (ADR 0112).
    HiddenDefinitions,
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rebase(error) => write!(f, "{error}"),
            Self::Drafts(error) => write!(f, "{error}"),
            Self::MissingProposal(name) => write!(f, "there is no proposal/{name}"),
            Self::Derived(error) => write!(f, "{error}"),
            Self::Objects(error) => write!(f, "{error}"),
            Self::Planning(error) => write!(f, "{error}"),
            Self::Log(error) => write!(f, "{error}"),
            Self::Definitions { file, reason } => write!(f, "{file}: {reason}"),
            Self::HiddenDefinitions => {
                f.write_str("a check file the draft would land cannot be read")
            }
        }
    }
}

impl std::error::Error for PlanError {}

impl From<LandError> for PlanError {
    fn from(error: LandError) -> Self {
        Self::Rebase(error)
    }
}

impl From<DraftStoreError> for PlanError {
    fn from(error: DraftStoreError) -> Self {
        Self::Drafts(error)
    }
}

impl From<DerivedDataError> for PlanError {
    fn from(error: DerivedDataError) -> Self {
        Self::Derived(error)
    }
}

impl From<ObjectStoreError> for PlanError {
    fn from(error: ObjectStoreError) -> Self {
        Self::Objects(error)
    }
}

impl From<CheckPlanningError> for PlanError {
    fn from(error: CheckPlanningError) -> Self {
        Self::Planning(error)
    }
}

impl From<ChangesetLogError> for PlanError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}

/// Why a repository's checks were not read or changed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ChecksError {
    /// The caller may not do what it asked.
    Access(AccessError),
    /// The job queue refused or failed.
    Queue(JobQueueError),
    /// The check planning refused or failed.
    Planning(CheckPlanningError),
    /// The changeset log failed.
    Log(ChangesetLogError),
    /// A blocking job timed out and its changeset was not reverted.
    Revert(RevertError),
    /// A draft's plan was not made.
    Plan(PlanError),
    /// Derived data failed while the tree a listing is of was read.
    Derived(DerivedDataError),
    /// The positions checks are planned to failed.
    Positions(CheckPositionsError),
    /// The checks landings owe failed.
    Owed(OwedChecksError),
}

impl fmt::Display for ChecksError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Access(error) => write!(f, "{error}"),
            Self::Queue(error) => write!(f, "{error}"),
            Self::Planning(error) => write!(f, "{error}"),
            Self::Log(error) => write!(f, "{error}"),
            Self::Revert(error) => write!(f, "{error}"),
            Self::Plan(error) => write!(f, "{error}"),
            Self::Derived(error) => write!(f, "{error}"),
            Self::Positions(error) => write!(f, "{error}"),
            Self::Owed(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ChecksError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Access(error) => Some(error),
            Self::Queue(error) => Some(error),
            Self::Planning(error) => Some(error),
            Self::Log(error) => Some(error),
            Self::Revert(error) => Some(error),
            Self::Plan(error) => Some(error),
            Self::Derived(error) => Some(error),
            Self::Positions(error) => Some(error),
            Self::Owed(error) => Some(error),
        }
    }
}

impl From<CheckPositionsError> for ChecksError {
    fn from(error: CheckPositionsError) -> Self {
        Self::Positions(error)
    }
}

impl From<OwedChecksError> for ChecksError {
    fn from(error: OwedChecksError) -> Self {
        Self::Owed(error)
    }
}

impl From<DerivedDataError> for ChecksError {
    fn from(error: DerivedDataError) -> Self {
        Self::Derived(error)
    }
}

impl From<AccessError> for ChecksError {
    fn from(error: AccessError) -> Self {
        Self::Access(error)
    }
}

impl From<JobQueueError> for ChecksError {
    fn from(error: JobQueueError) -> Self {
        Self::Queue(error)
    }
}

impl From<CheckPlanningError> for ChecksError {
    fn from(error: CheckPlanningError) -> Self {
        Self::Planning(error)
    }
}

impl From<ChangesetLogError> for ChecksError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}

impl From<RevertError> for ChecksError {
    fn from(error: RevertError) -> Self {
        Self::Revert(error)
    }
}

impl From<PlanError> for ChecksError {
    fn from(error: PlanError) -> Self {
        Self::Plan(error)
    }
}
