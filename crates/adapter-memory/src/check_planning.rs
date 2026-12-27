use std::sync::{Arc, Mutex};

use app::domain::checks::check::CheckKey;
use app::domain::checks::job::{Job, JobId, JobState, NewJob, Resolution};
use app::domain::checks::revert::Revert;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::port::driven::checks::check_planning::{CheckPlanning, CheckPlanningError};
use app::port::driven::checks::unstated_jobs::{UnstatedJobs, UnstatedJobsError};

use crate::job_queue::{Jobs, MemoryJobQueue, wall_clock};
use crate::lock;

/// The check planning in memory, over the job records of a [`MemoryJobQueue`]: the jobs it
/// queues are those the queue hands to runners.
pub struct MemoryCheckPlanning {
    jobs: Arc<Mutex<Jobs>>,
}

impl MemoryCheckPlanning {
    /// The planning of the jobs `queue` holds.
    #[must_use]
    pub fn over(queue: &MemoryJobQueue) -> Self {
        Self {
            jobs: queue.records(),
        }
    }
}

#[async_trait::async_trait]
impl UnstatedJobs for MemoryCheckPlanning {
    async fn unstated(
        &self,
        after: Option<JobId>,
        limit: usize,
    ) -> Result<Vec<Job>, UnstatedJobsError> {
        let held = lock(&self.jobs);
        Ok(held
            .held
            .values()
            .filter(|job| {
                after.is_none_or(|after| job.id > after)
                    && job.state.is_finished()
                    && job.state != JobState::Skipped
                    && !held.stated.contains(&job.id)
            })
            .take(limit)
            .cloned()
            .collect())
    }

    async fn stated(&self, job: JobId) -> Result<(), UnstatedJobsError> {
        lock(&self.jobs).stated.insert(job);
        Ok(())
    }
}

#[async_trait::async_trait]
impl CheckPlanning for MemoryCheckPlanning {
    async fn queue(&self, jobs: Vec<NewJob>) -> Result<Vec<JobId>, CheckPlanningError> {
        let mut held = lock(&self.jobs);
        Ok(jobs
            .into_iter()
            .map(|new| held.add(new, JobState::Waiting, Vec::new()).id)
            .collect())
    }

    async fn resolve(
        &self,
        job: JobId,
        resolution: Resolution,
    ) -> Result<bool, CheckPlanningError> {
        let mut held = lock(&self.jobs);
        let found = held
            .held
            .get_mut(&job)
            .ok_or(CheckPlanningError::NotFound(job))?;
        if found.state != JobState::Waiting {
            return Ok(false);
        }
        match resolution {
            Resolution::Queue { key } => {
                found.state = JobState::Queued;
                found.key = Some(key);
                found.times.queued_at = Some(wall_clock());
            }
            Resolution::Cache { key, output_tree } => {
                found.state = JobState::Cached;
                found.key = Some(key);
                found.output_tree = Some(output_tree);
            }
            Resolution::Skip => found.state = JobState::Skipped,
        }
        if found.state.is_finished() {
            found.times.ended_at = Some(wall_clock());
        }
        Ok(true)
    }

    async fn passed_with_key(
        &self,
        repository: RepositoryId,
        key: CheckKey,
    ) -> Result<Option<Address>, CheckPlanningError> {
        Ok(lock(&self.jobs)
            .held
            .values()
            .filter(|job| {
                job.repository == repository
                    && job.state == JobState::Passed
                    && job.key == Some(key)
            })
            .find_map(|job| job.output_tree))
    }

    async fn record_failed(&self, job: NewJob, output: Vec<u8>) -> Result<Job, CheckPlanningError> {
        Ok(lock(&self.jobs).add(job, JobState::Failed, output))
    }

    async fn reserve_revert(&self, job: JobId) -> Result<bool, CheckPlanningError> {
        let mut held = lock(&self.jobs);
        let found = held
            .held
            .get(&job)
            .ok_or(CheckPlanningError::NotFound(job))?;
        let key = (found.repository, found.changeset);
        Ok(held.reserved.insert(key))
    }

    async fn record_revert(&self, job: JobId, revert: Revert) -> Result<Job, CheckPlanningError> {
        let mut held = lock(&self.jobs);
        let found = held
            .held
            .get_mut(&job)
            .ok_or(CheckPlanningError::NotFound(job))?;
        found.revert = Some(revert);
        Ok(found.clone())
    }

    async fn of_changeset(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<Vec<Job>, CheckPlanningError> {
        Ok(lock(&self.jobs)
            .held
            .values()
            .filter(|job| job.repository == repository && job.changeset == changeset)
            .cloned()
            .collect())
    }
}
