//! The planning of the checks of landed changesets (ADR 0035): their jobs recorded as waiting
//! until the checks they need have ended, each then queued for the job queue, passed from the
//! result cache (ADR 0049) or skipped, and the revert a blocking failure reserves and records.
//! The job records it plans are those the job queue hands to runners.

use std::fmt;

use crate::domain::checks::check::CheckKey;
use crate::domain::checks::job::{Job, JobId, NewJob, Resolution};
use crate::domain::checks::revert::Revert;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;

/// Plans the checks of landed changesets.
#[async_trait::async_trait]
pub trait CheckPlanning: Send + Sync {
    /// Records `jobs` as waiting, for [`CheckPlanning::resolve`] to queue, and returns their identifiers
    /// in the order given. Identifiers grow with the order recorded. A waiting job is not claimed.
    ///
    /// A job is unique by its repository, changeset and check, the check by folder and name:
    /// where one is held already it is left as it is, and its identifier is returned.
    ///
    /// # Errors
    ///
    /// [`CheckPlanningError::Backend`] where the planning fails; no job is then queued.
    async fn queue(&self, jobs: Vec<NewJob>) -> Result<Vec<JobId>, CheckPlanningError>;

    /// Settles the waiting `job` as `resolution` says: queued for a runner under its key, passed
    /// from the cache with the output tree of the run that passed, or skipped. Returns whether it
    /// did; `false` where `job` is no longer waiting, which leaves it as it is.
    ///
    /// # Errors
    ///
    /// [`CheckPlanningError::NotFound`] where there is no such job.
    async fn resolve(&self, job: JobId, resolution: Resolution)
    -> Result<bool, CheckPlanningError>;

    /// The output tree of a run in `repository` that passed with `key`; `None` where none did.
    /// Only a run that passed answers: a failed, timed-out or cancelled run is never cached, and
    /// neither is a result taken from the cache, which stands for the run it took it from.
    ///
    /// # Errors
    ///
    /// [`CheckPlanningError::Backend`] where the planning fails.
    async fn passed_with_key(
        &self,
        repository: RepositoryId,
        key: CheckKey,
    ) -> Result<Option<Address>, CheckPlanningError>;

    /// Records `job` as failed without running it, with `output` as what it says, and returns it
    /// as recorded.
    ///
    /// Where the check already has a job in the changeset, that job is returned unchanged.
    ///
    /// # Errors
    ///
    /// [`CheckPlanningError::Backend`] where the planning fails.
    async fn record_failed(&self, job: NewJob, output: Vec<u8>) -> Result<Job, CheckPlanningError>;

    /// Reserves the revert of the changeset `job` belongs to, for `job`. Of all the jobs of one
    /// changeset, however many ask at once, exactly one is answered `true`; the others are
    /// answered `false`. A reservation is never released, so a revert that failed after it is not
    /// tried again.
    ///
    /// # Errors
    ///
    /// [`CheckPlanningError::NotFound`] where there is no such job.
    async fn reserve_revert(&self, job: JobId) -> Result<bool, CheckPlanningError>;

    /// Records `revert` with the result of `job` and returns the job as it now stands, which
    /// completes the reservation of the revert. A later record for the same job replaces the
    /// earlier one.
    ///
    /// # Errors
    ///
    /// [`CheckPlanningError::NotFound`] where there is no such job.
    async fn record_revert(&self, job: JobId, revert: Revert) -> Result<Job, CheckPlanningError>;

    /// The jobs of `changeset` in `repository`, oldest first.
    ///
    /// # Errors
    ///
    /// [`CheckPlanningError::Backend`] where the planning fails.
    async fn of_changeset(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<Vec<Job>, CheckPlanningError>;
}

/// Why the check planning refused or did not answer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum CheckPlanningError {
    /// There is no such job.
    NotFound(JobId),
    /// The planning's backend failed; carries a description.
    Backend(String),
}

impl fmt::Display for CheckPlanningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "no job {id}"),
            Self::Backend(description) => write!(f, "check planning failed: {description}"),
        }
    }
}

impl std::error::Error for CheckPlanningError {}
