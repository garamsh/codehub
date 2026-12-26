//! The failures shared by the driving ports that act on a landing or on a blocking check ending
//! in failure: the checks could not be queued, or the changeset could not be reverted.

use std::fmt;

use crate::domain::organisation::repository::RepositoryId;
use crate::port::driven::checks::check_planning::CheckPlanningError;
use crate::port::driven::checks::job_queue::JobQueueError;
use crate::port::driven::index::derived_data::DerivedDataError;
use crate::port::driven::ledger::changeset_log::ChangesetLogError;
use crate::port::driven::organisation::repository_directory::DirectoryError;
use crate::port::driven::store::object_store::ObjectStoreError;
use crate::port::driving::workspaces::source_control::LandError;

/// Why the checks of a landed changeset were not queued.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum QueueChecksError {
    /// The repository directory failed.
    Directory(DirectoryError),
    /// The directory knows no such repository.
    NoRepository(RepositoryId),
    /// Derived data failed.
    Derived(DerivedDataError),
    /// The object store failed.
    Objects(ObjectStoreError),
    /// The check planning refused or failed.
    Planning(CheckPlanningError),
    /// The changeset log failed.
    Log(ChangesetLogError),
}

impl fmt::Display for QueueChecksError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Directory(error) => write!(f, "{error}"),
            Self::NoRepository(repository) => write!(f, "no repository {repository}"),
            Self::Derived(error) => write!(f, "{error}"),
            Self::Objects(error) => write!(f, "{error}"),
            Self::Planning(error) => write!(f, "{error}"),
            Self::Log(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for QueueChecksError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Directory(error) => Some(error),
            Self::NoRepository(_) => None,
            Self::Derived(error) => Some(error),
            Self::Objects(error) => Some(error),
            Self::Planning(error) => Some(error),
            Self::Log(error) => Some(error),
        }
    }
}

impl From<DirectoryError> for QueueChecksError {
    fn from(error: DirectoryError) -> Self {
        Self::Directory(error)
    }
}

impl From<DerivedDataError> for QueueChecksError {
    fn from(error: DerivedDataError) -> Self {
        Self::Derived(error)
    }
}

impl From<ObjectStoreError> for QueueChecksError {
    fn from(error: ObjectStoreError) -> Self {
        Self::Objects(error)
    }
}

impl From<CheckPlanningError> for QueueChecksError {
    fn from(error: CheckPlanningError) -> Self {
        Self::Planning(error)
    }
}

impl From<ChangesetLogError> for QueueChecksError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}

/// Why the revert of a changeset whose blocking check ended in failure failed. The check's result
/// is recorded all the same.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum RevertError {
    /// The job queue refused or failed.
    Queue(JobQueueError),
    /// The check planning refused or failed.
    Planning(CheckPlanningError),
    /// The changeset log failed.
    Log(ChangesetLogError),
    /// Derived data failed.
    Derived(DerivedDataError),
    /// The revert could not be landed, for a reason other than a conflict;
    /// [`LandError::MainMoved`] where `main` kept moving through every attempt.
    Land(LandError),
    /// The revert landed and `main` advanced, but its checks were not queued; carries why.
    ChecksNotQueued(QueueChecksError),
    /// The revert failed after its reservation and the failure could not be recorded with the job,
    /// so the job shows no revert although the changeset will not be tried again; carries the
    /// failure of the revert and the failure of the recording.
    Unrecorded {
        /// Why the revert failed.
        error: Box<RevertError>,
        /// Why the failure could not be recorded.
        recording: CheckPlanningError,
    },
}

impl fmt::Display for RevertError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Queue(error) => write!(f, "{error}"),
            Self::Planning(error) => write!(f, "{error}"),
            Self::Log(error) => write!(f, "{error}"),
            Self::Derived(error) => write!(f, "{error}"),
            Self::Land(error) => write!(f, "revert not landed: {error}"),
            Self::ChecksNotQueued(cause) => write!(f, "revert's checks not queued: {cause}"),
            Self::Unrecorded { error, recording } => {
                write!(f, "{error}; the failure was not recorded: {recording}")
            }
        }
    }
}

impl std::error::Error for RevertError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Queue(error) => Some(error),
            Self::Planning(error) => Some(error),
            Self::Log(error) => Some(error),
            Self::Derived(error) => Some(error),
            Self::Land(error) => Some(error),
            Self::ChecksNotQueued(error) => Some(error),
            Self::Unrecorded { error, .. } => Some(error.as_ref()),
        }
    }
}

impl From<JobQueueError> for RevertError {
    fn from(error: JobQueueError) -> Self {
        Self::Queue(error)
    }
}

impl From<CheckPlanningError> for RevertError {
    fn from(error: CheckPlanningError) -> Self {
        Self::Planning(error)
    }
}

impl From<ChangesetLogError> for RevertError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}

impl From<DerivedDataError> for RevertError {
    fn from(error: DerivedDataError) -> Self {
        Self::Derived(error)
    }
}
