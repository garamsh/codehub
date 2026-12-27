//! The jobs that have ended and that the ledger has not been told of (ADR 0129).

use std::fmt;

use crate::domain::checks::job::{Job, JobId};
/// The jobs could not be read or marked.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum UnstatedJobsError {
    /// The jobs' backend failed; carries a description.
    Backend(String),
}

impl fmt::Display for UnstatedJobsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(reason) => write!(f, "the jobs that are not stated: {reason}"),
        }
    }
}

impl std::error::Error for UnstatedJobsError {}

/// Holds which jobs the ledger has been told of.
#[async_trait::async_trait]
pub trait UnstatedJobs: Send + Sync {
    /// Up to `limit` jobs after `after`, in the order of their ids, that ended with a conclusion
    /// and are not marked as stated. A skipped job has no conclusion.
    ///
    /// # Errors
    ///
    /// [`UnstatedJobsError::Backend`] where the jobs fail.
    async fn unstated(
        &self,
        after: Option<JobId>,
        limit: usize,
    ) -> Result<Vec<Job>, UnstatedJobsError>;

    /// Marks `job` as stated. Marking a job that is not there is not an error.
    ///
    /// # Errors
    ///
    /// [`UnstatedJobsError::Backend`] where the jobs fail.
    async fn stated(&self, job: JobId) -> Result<(), UnstatedJobsError>;
}
