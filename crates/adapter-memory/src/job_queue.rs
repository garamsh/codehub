use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use app::domain::access::principal::PrincipalId;
use app::domain::checks::check::CheckKey;
use app::domain::checks::job::{
    Heartbeat, Job, JobId, JobResult, JobState, NewJob, Resolution, StopReason, release_wait,
};
use app::domain::checks::job_token::JobTokenHash;
use app::domain::checks::pool::{InstanceName, InstanceRecord, RunnerStatement};
use app::domain::checks::run::{NewRun, NotWritten, Run, RunId, RunOutcome, RunResult, RunState};
use app::domain::checks::runner::RegistrationId;
use app::domain::source::address::Address;
use app::domain::source::changeset::Change;
use app::domain::source::draft::Instance;
use app::domain::source::revert::Revert;
use app::domain::tenancy::name::{DraftName, OrganisationName};
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::checks::job_queue::{
    JobKind, JobQueue, JobQueueError, Referenced, Reporter, TokenClaim,
};

use crate::lock;
use crate::runner_registry::{MemoryRunnerRegistry, Registrations};

#[derive(Default)]
struct Jobs {
    issued: u64,
    held: BTreeMap<JobId, Job>,
    instances: BTreeMap<(RegistrationId, InstanceName), i64>,
    assigned: BTreeMap<JobId, InstanceName>,
    runs: BTreeMap<RunId, Run>,
    reserved: BTreeSet<(RepositoryId, Address)>,
    /// The token hash of the latest claim of each job and run, by number.
    tokens: BTreeMap<u64, JobTokenHash>,
    /// The jobs and runs their own agents reported.
    reported: BTreeSet<u64>,
    /// Of each job given back, how many times it was, and the time before which it is not
    /// claimed again.
    released: BTreeMap<JobId, (u32, i64)>,
    /// How many times each check's job has been claimed.
    attempts: BTreeMap<JobId, u32>,
}

impl Jobs {
    /// Whether `reporter` may end the job or run numbered `number`.
    fn admits(&self, number: u64, reporter: Reporter) -> bool {
        match reporter {
            Reporter::Runner => true,
            Reporter::Job(token) => self
                .tokens
                .get(&number)
                .is_some_and(|held| held.matches(&token)),
        }
    }

    fn ended_by(&mut self, number: u64, reporter: Reporter) {
        if matches!(reporter, Reporter::Job(_)) {
            self.reported.insert(number);
        }
    }

    /// The registration holding the job or run numbered `job`.
    fn runner_of(&self, job: JobId) -> Option<RegistrationId> {
        if let Some(found) = self.held.get(&job) {
            return matches!(found.state, JobState::Running { .. })
                .then_some(found.runner)
                .flatten();
        }
        self.runs
            .get(&RunId::new(job.value()))
            .filter(|run| {
                matches!(
                    run.state,
                    RunState::Running { .. } | RunState::Reporting { .. }
                )
            })
            .and_then(|run| run.runner)
    }

    /// The job of `new`'s check in its changeset: the one held, or else a new one in `state`.
    fn add(&mut self, new: NewJob, state: JobState, output: Vec<u8>) -> Job {
        let held = self.held.values().find(|job| {
            job.repository == new.repository
                && job.changeset == new.changeset
                && job.check.folder == new.check.folder
                && job.check.name == new.check.name
        });
        if let Some(job) = held {
            return job.clone();
        }
        self.issued = self.issued.saturating_add(1);
        let job = Job {
            id: JobId::new(self.issued),
            organisation: new.organisation,
            repository: new.repository,
            changeset: new.changeset,
            check: new.check,
            state,
            key: None,
            output_tree: None,
            runner: None,
            exit_code: None,
            output,
            revert: None,
        };
        self.held.insert(job.id, job.clone());
        job
    }
}

/// A job queue in memory; it numbers jobs from 1 in the order they were queued. A claim holds the
/// lock of its registry, so no pool changes while a job is taken.
pub struct MemoryJobQueue {
    jobs: Arc<Mutex<Jobs>>,
    registrations: Arc<Mutex<Registrations>>,
}

/// Cancels the work of a [`MemoryJobQueue`]'s repositories, for the directory that deletes them.
pub(crate) struct Cancellation {
    jobs: Arc<Mutex<Jobs>>,
}

impl Cancellation {
    /// Cancels the unfinished jobs and runs of `repositories`. A run being reported cannot be
    /// cancelled.
    pub(crate) fn cancel(&self, repositories: &[RepositoryId]) {
        let mut held = lock(&self.jobs);
        for job in held.held.values_mut() {
            if repositories.contains(&job.repository) && !job.state.is_finished() {
                job.state = JobState::Cancelled;
            }
        }
        for run in held.runs.values_mut() {
            if repositories.contains(&run.request.repository)
                && matches!(run.state, RunState::Queued | RunState::Running { .. })
            {
                run.state = RunState::Cancelled;
            }
        }
    }
}

impl MemoryJobQueue {
    /// An empty queue whose jobs go to the registrations of `registry`.
    #[must_use]
    pub fn serving(registry: &MemoryRunnerRegistry) -> Self {
        Self {
            jobs: Arc::default(),
            registrations: registry.shared(),
        }
    }

    pub(crate) fn cancellation(&self) -> Cancellation {
        Cancellation {
            jobs: Arc::clone(&self.jobs),
        }
    }
}

fn held_by(run: &Run, runners: &[RegistrationId]) -> bool {
    run.runner.is_some_and(|runner| runners.contains(&runner))
}

fn not_found(run: RunId) -> JobQueueError {
    JobQueueError::NotFound(JobId::new(run.value()))
}

/// Records which instance holds `job`, just claimed by `runner`.
fn assign(assigned: &mut BTreeMap<JobId, InstanceName>, job: JobId, runner: &RunnerStatement) {
    match &runner.instance {
        Some(instance) => assigned.insert(job, instance.clone()),
        None => assigned.remove(&job),
    };
}

fn seconds(timeout: u64) -> i64 {
    i64::try_from(timeout).unwrap_or(i64::MAX)
}

#[async_trait::async_trait]
impl JobQueue for MemoryJobQueue {
    async fn queue(&self, jobs: Vec<NewJob>) -> Result<Vec<JobId>, JobQueueError> {
        let mut held = lock(&self.jobs);
        Ok(jobs
            .into_iter()
            .map(|new| held.add(new, JobState::Waiting, Vec::new()).id)
            .collect())
    }

    async fn resolve(&self, job: JobId, resolution: Resolution) -> Result<bool, JobQueueError> {
        let mut held = lock(&self.jobs);
        let found = held
            .held
            .get_mut(&job)
            .ok_or(JobQueueError::NotFound(job))?;
        if found.state != JobState::Waiting {
            return Ok(false);
        }
        match resolution {
            Resolution::Queue { key } => {
                found.state = JobState::Queued;
                found.key = Some(key);
            }
            Resolution::Cache { key, output_tree } => {
                found.state = JobState::Cached;
                found.key = Some(key);
                found.output_tree = Some(output_tree);
            }
            Resolution::Skip => found.state = JobState::Skipped,
        }
        Ok(true)
    }

    async fn passed_with_key(
        &self,
        repository: RepositoryId,
        key: CheckKey,
    ) -> Result<Option<Address>, JobQueueError> {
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

    async fn record_failed(&self, job: NewJob, output: Vec<u8>) -> Result<Job, JobQueueError> {
        Ok(lock(&self.jobs).add(job, JobState::Failed, output))
    }

    async fn claim(
        &self,
        registrations: &[RegistrationId],
        runner: &RunnerStatement,
        now: i64,
        lease: i64,
        token: JobTokenHash,
    ) -> Result<Option<Job>, JobQueueError> {
        let registry = lock(&self.registrations);
        let registrations = registry.claiming(registrations, runner.isolation);
        let mut held = lock(&self.jobs);
        let Jobs {
            held: jobs,
            tokens,
            assigned,
            released,
            attempts,
            ..
        } = &mut *held;
        for job in jobs.values_mut() {
            let held_back = released
                .get(&job.id)
                .is_some_and(|(_, claimable)| *claimable > now);
            if job.state != JobState::Queued || held_back {
                continue;
            }
            let Some(registration) = registrations
                .iter()
                .filter(|registration| registration.matches(job))
                .min_by_key(|registration| registration.id)
            else {
                continue;
            };
            job.state = JobState::Running {
                lease_expires_at: now.saturating_add(lease),
                deadline: now.saturating_add(seconds(job.check.timeout.seconds())),
            };
            job.runner = Some(registration.id);
            tokens.insert(job.id.value(), token);
            *attempts.entry(job.id).or_default() += 1;
            assign(assigned, job.id, runner);
            return Ok(Some(job.clone()));
        }
        Ok(None)
    }

    async fn heartbeat(
        &self,
        job: JobId,
        runners: &[RegistrationId],
        now: i64,
        lease: i64,
    ) -> Result<Heartbeat, JobQueueError> {
        let mut held = lock(&self.jobs);
        let reported = held.reported.contains(&job.value());
        let found = held
            .held
            .get_mut(&job)
            .filter(|found| found.runner.is_some_and(|runner| runners.contains(&runner)))
            .ok_or(JobQueueError::NotFound(job))?;
        match found.state {
            JobState::Running { deadline, .. } if deadline <= now => {
                Ok(Heartbeat::Stop(StopReason::TimedOut))
            }
            JobState::Running { deadline, .. } => {
                found.state = JobState::Running {
                    lease_expires_at: now.saturating_add(lease),
                    deadline,
                };
                Ok(Heartbeat::Continue)
            }
            JobState::Passed | JobState::Failed if reported => Ok(Heartbeat::Ended),
            JobState::Cancelled => Ok(Heartbeat::Stop(StopReason::Cancelled)),
            JobState::TimedOut => Ok(Heartbeat::Stop(StopReason::TimedOut)),
            JobState::Waiting
            | JobState::Queued
            | JobState::Passed
            | JobState::Failed
            | JobState::Skipped
            | JobState::Cached => Err(JobQueueError::NotFound(job)),
        }
    }

    async fn running(&self, job: JobId, runners: &[RegistrationId]) -> Result<Job, JobQueueError> {
        lock(&self.jobs)
            .held
            .get(&job)
            .filter(|found| {
                matches!(found.state, JobState::Running { .. })
                    && found.runner.is_some_and(|runner| runners.contains(&runner))
            })
            .cloned()
            .ok_or(JobQueueError::NotFound(job))
    }

    async fn complete(
        &self,
        job: JobId,
        runners: &[RegistrationId],
        result: JobResult,
        output_tree: Address,
        reporter: Reporter,
    ) -> Result<Job, JobQueueError> {
        let mut held = lock(&self.jobs);
        if !held.admits(job.value(), reporter) {
            return Err(JobQueueError::NotFound(job));
        }
        let found = held
            .held
            .get_mut(&job)
            .filter(|found| {
                matches!(found.state, JobState::Running { .. })
                    && found.runner.is_some_and(|runner| runners.contains(&runner))
            })
            .ok_or(JobQueueError::NotFound(job))?;
        found.state = result.outcome.state();
        found.output_tree = Some(output_tree);
        found.exit_code = result.exit_code;
        found.output = result.output;
        let ended = found.clone();
        held.ended_by(job.value(), reporter);
        Ok(ended)
    }

    async fn cancel(
        &self,
        organisation: &OrganisationName,
        job: JobId,
    ) -> Result<Job, JobQueueError> {
        let mut held = lock(&self.jobs);
        let found = held
            .held
            .get_mut(&job)
            .filter(|found| found.organisation == *organisation)
            .ok_or(JobQueueError::NotFound(job))?;
        if found.state.is_finished() {
            return Err(JobQueueError::Finished(job));
        }
        found.state = JobState::Cancelled;
        Ok(found.clone())
    }

    async fn reserve_revert(&self, job: JobId) -> Result<bool, JobQueueError> {
        let mut held = lock(&self.jobs);
        let found = held.held.get(&job).ok_or(JobQueueError::NotFound(job))?;
        let key = (found.repository, found.changeset);
        Ok(held.reserved.insert(key))
    }

    async fn record_revert(&self, job: JobId, revert: Revert) -> Result<Job, JobQueueError> {
        let mut held = lock(&self.jobs);
        let found = held
            .held
            .get_mut(&job)
            .ok_or(JobQueueError::NotFound(job))?;
        found.revert = Some(revert);
        Ok(found.clone())
    }

    async fn of_changeset(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<Vec<Job>, JobQueueError> {
        Ok(lock(&self.jobs)
            .held
            .values()
            .filter(|job| job.repository == repository && job.changeset == changeset)
            .cloned()
            .collect())
    }

    async fn queue_run(&self, run: NewRun) -> Result<Run, JobQueueError> {
        let mut held = lock(&self.jobs);
        held.issued = held.issued.saturating_add(1);
        let run = Run {
            id: RunId::new(held.issued),
            state: RunState::Queued,
            request: run,
            runner: None,
            result: None,
        };
        held.runs.insert(run.id, run.clone());
        Ok(run)
    }

    async fn run(&self, run: RunId) -> Result<Run, JobQueueError> {
        lock(&self.jobs)
            .runs
            .get(&run)
            .cloned()
            .ok_or_else(|| not_found(run))
    }

    async fn cancel_run(&self, run: RunId) -> Result<Run, JobQueueError> {
        let mut held = lock(&self.jobs);
        let found = held.runs.get_mut(&run).ok_or_else(|| not_found(run))?;
        if found.state.ended() || matches!(found.state, RunState::Reporting { .. }) {
            return Err(JobQueueError::Finished(JobId::new(run.value())));
        }
        found.state = RunState::Cancelled;
        Ok(found.clone())
    }

    async fn latest_run(
        &self,
        repository: RepositoryId,
        principal: PrincipalId,
        draft: &DraftName,
        instance: Instance,
    ) -> Result<Option<Run>, JobQueueError> {
        Ok(lock(&self.jobs)
            .runs
            .values()
            .rev()
            .find(|run| {
                run.state.ended()
                    && run.request.repository == repository
                    && run.request.principal == principal
                    && run.request.draft == *draft
                    && run.request.instance == instance
            })
            .cloned())
    }

    async fn open_runs(
        &self,
        repository: RepositoryId,
        principal: PrincipalId,
        draft: &DraftName,
        instance: Instance,
    ) -> Result<Vec<RunId>, JobQueueError> {
        Ok(lock(&self.jobs)
            .runs
            .iter()
            .filter(|(_, run)| {
                !run.state.ended()
                    && run.request.repository == repository
                    && run.request.principal == principal
                    && run.request.draft == *draft
                    && run.request.instance == instance
            })
            .map(|(id, _)| *id)
            .collect())
    }

    async fn claim_run(
        &self,
        registrations: &[RegistrationId],
        runner: &RunnerStatement,
        now: i64,
        lease: i64,
        token: JobTokenHash,
    ) -> Result<Option<Run>, JobQueueError> {
        let registry = lock(&self.registrations);
        let registrations = registry.claiming(registrations, runner.isolation);
        let mut held = lock(&self.jobs);
        let Jobs {
            runs,
            tokens,
            assigned,
            ..
        } = &mut *held;
        for run in runs.values_mut() {
            if run.state != RunState::Queued {
                continue;
            }
            let Some(registration) = registrations
                .iter()
                .filter(|registration| registration.takes_run(&run.request))
                .min_by_key(|registration| registration.id)
            else {
                continue;
            };
            run.state = RunState::Running {
                lease_expires_at: now.saturating_add(lease),
                deadline: now.saturating_add(seconds(run.request.timeout.seconds())),
            };
            run.runner = Some(registration.id);
            tokens.insert(run.id.value(), token);
            assign(assigned, JobId::new(run.id.value()), runner);
            return Ok(Some(run.clone()));
        }
        Ok(None)
    }

    async fn heartbeat_run(
        &self,
        run: RunId,
        runners: &[RegistrationId],
        now: i64,
        lease: i64,
    ) -> Result<Heartbeat, JobQueueError> {
        let mut held = lock(&self.jobs);
        let reported = held.reported.contains(&run.value());
        let found = held
            .runs
            .get_mut(&run)
            .filter(|found| found.runner.is_some_and(|runner| runners.contains(&runner)))
            .ok_or_else(|| not_found(run))?;
        match found.state {
            RunState::Running { deadline, .. } if deadline <= now => {
                Ok(Heartbeat::Stop(StopReason::TimedOut))
            }
            RunState::Running { deadline, .. } => {
                found.state = RunState::Running {
                    lease_expires_at: now.saturating_add(lease),
                    deadline,
                };
                Ok(Heartbeat::Continue)
            }
            RunState::Reporting { .. } | RunState::Finished if reported => Ok(Heartbeat::Ended),
            RunState::Reporting { .. } => Ok(Heartbeat::Continue),
            RunState::Cancelled => Ok(Heartbeat::Stop(StopReason::Cancelled)),
            RunState::TimedOut => Ok(Heartbeat::Stop(StopReason::TimedOut)),
            RunState::Queued | RunState::Finished => Err(not_found(run)),
        }
    }

    async fn held_run(&self, run: RunId, runners: &[RegistrationId]) -> Result<Run, JobQueueError> {
        lock(&self.jobs)
            .runs
            .get(&run)
            .filter(|found| {
                held_by(found, runners)
                    && match found.state {
                        RunState::Running { .. } => true,
                        RunState::Cancelled | RunState::TimedOut => found.result.is_none(),
                        RunState::Queued | RunState::Reporting { .. } | RunState::Finished => false,
                    }
            })
            .cloned()
            .ok_or_else(|| not_found(run))
    }

    async fn begin_report(
        &self,
        run: RunId,
        runners: &[RegistrationId],
        now: i64,
        lease: i64,
        reporter: Reporter,
    ) -> Result<Run, JobQueueError> {
        let mut held = lock(&self.jobs);
        if !held.admits(run.value(), reporter) {
            return Err(not_found(run));
        }
        let found = held
            .runs
            .get_mut(&run)
            .filter(|found| {
                held_by(found, runners) && matches!(found.state, RunState::Running { .. })
            })
            .ok_or_else(|| not_found(run))?;
        found.state = RunState::Reporting {
            deadline: now.saturating_add(lease),
        };
        let begun = found.clone();
        held.ended_by(run.value(), reporter);
        Ok(begun)
    }

    async fn complete_run(
        &self,
        run: RunId,
        runners: &[RegistrationId],
        result: RunResult,
    ) -> Result<Run, JobQueueError> {
        let mut held = lock(&self.jobs);
        let found = held
            .runs
            .get_mut(&run)
            .filter(|found| {
                held_by(found, runners)
                    && match found.state {
                        RunState::Reporting { .. } => true,
                        RunState::Cancelled | RunState::TimedOut => found.result.is_none(),
                        RunState::Queued | RunState::Running { .. } | RunState::Finished => false,
                    }
            })
            .ok_or_else(|| not_found(run))?;
        if matches!(found.state, RunState::Reporting { .. }) {
            found.state = RunState::Finished;
        }
        found.result = Some(result);
        Ok(found.clone())
    }

    async fn token_claim(&self, job: JobId, now: i64) -> Result<Option<TokenClaim>, JobQueueError> {
        let held = lock(&self.jobs);
        let found = match (held.held.get(&job), held.runs.get(&RunId::new(job.value()))) {
            (Some(check), _) => match check.state {
                JobState::Running {
                    lease_expires_at,
                    deadline,
                } if lease_expires_at > now && deadline > now => check.runner.map(|runner| {
                    let attempt = held.attempts.get(&job).copied().unwrap_or_default();
                    (JobKind::Check { attempt }, runner)
                }),
                JobState::Waiting
                | JobState::Queued
                | JobState::Running { .. }
                | JobState::Passed
                | JobState::Failed
                | JobState::TimedOut
                | JobState::Cancelled
                | JobState::Skipped
                | JobState::Cached => None,
            },
            (None, Some(run)) => match run.state {
                RunState::Running {
                    lease_expires_at,
                    deadline,
                } if lease_expires_at > now && deadline > now => {
                    run.runner.map(|runner| (JobKind::Run, runner))
                }
                RunState::Queued
                | RunState::Running { .. }
                | RunState::Reporting { .. }
                | RunState::Cancelled
                | RunState::TimedOut
                | RunState::Finished => None,
            },
            (None, None) => None,
        };
        Ok(found.and_then(|(kind, runner)| {
            let token = *held.tokens.get(&job.value())?;
            Some(TokenClaim {
                kind,
                runner,
                token,
            })
        }))
    }

    async fn attend(
        &self,
        registrations: &[RegistrationId],
        instance: &InstanceName,
        now: i64,
    ) -> Result<(), JobQueueError> {
        let mut held = lock(&self.jobs);
        for registration in registrations {
            held.instances
                .insert((*registration, instance.clone()), now);
        }
        Ok(())
    }

    async fn touch(
        &self,
        job: JobId,
        registrations: &[RegistrationId],
        now: i64,
    ) -> Result<(), JobQueueError> {
        let mut held = lock(&self.jobs);
        let Some(runner) = held
            .runner_of(job)
            .filter(|runner| registrations.contains(runner))
        else {
            return Ok(());
        };
        if let Some(instance) = held.assigned.get(&job).cloned() {
            held.instances.insert((runner, instance), now);
        }
        Ok(())
    }

    async fn instances(
        &self,
        registrations: &[RegistrationId],
    ) -> Result<Vec<InstanceRecord>, JobQueueError> {
        let held = lock(&self.jobs);
        Ok(held
            .instances
            .iter()
            .filter(|((registration, _), _)| registrations.contains(registration))
            .map(|((registration, name), seen_at)| InstanceRecord {
                registration: *registration,
                name: name.clone(),
                seen_at: *seen_at,
                holds: held
                    .assigned
                    .iter()
                    .filter(|(job, instance)| {
                        *instance == name && held.runner_of(**job) == Some(*registration)
                    })
                    .map(|(job, _)| *job)
                    .collect(),
            })
            .collect())
    }

    async fn release(
        &self,
        job: JobId,
        runners: &[RegistrationId],
        now: i64,
    ) -> Result<(), JobQueueError> {
        let mut guard = lock(&self.jobs);
        let held = &mut *guard;
        if let Some(found) = held.held.get_mut(&job)
            && matches!(found.state, JobState::Running { .. })
            && found.runner.is_some_and(|runner| runners.contains(&runner))
        {
            found.state = JobState::Queued;
            found.runner = None;
            let (releases, claimable) = held.released.entry(job).or_default();
            *releases = releases.saturating_add(1);
            *claimable = now.saturating_add(release_wait(*releases));
            return Ok(());
        }
        let found = held
            .runs
            .get_mut(&RunId::new(job.value()))
            .filter(|found| {
                held_by(found, runners) && matches!(found.state, RunState::Running { .. })
            })
            .ok_or(JobQueueError::NotFound(job))?;
        found.state = RunState::Queued;
        found.runner = None;
        Ok(())
    }

    async fn held_among(
        &self,
        jobs: &[JobId],
        organisations: &[OrganisationName],
    ) -> Result<Vec<JobId>, JobQueueError> {
        let held = lock(&self.jobs);
        Ok(jobs
            .iter()
            .copied()
            .filter(|job| {
                held.held.get(job).is_some_and(|check| {
                    organisations.contains(&check.organisation)
                        && matches!(check.state, JobState::Running { .. })
                }) || held.runs.get(&RunId::new(job.value())).is_some_and(|run| {
                    organisations.contains(&run.request.organisation)
                        && matches!(
                            run.state,
                            RunState::Running { .. } | RunState::Reporting { .. }
                        )
                })
            })
            .collect())
    }

    async fn expire_runs(&self, now: i64) -> Result<(), JobQueueError> {
        for run in lock(&self.jobs).runs.values_mut() {
            match run.state {
                RunState::Running {
                    lease_expires_at,
                    deadline,
                } => {
                    if deadline <= now {
                        run.state = RunState::TimedOut;
                    } else if lease_expires_at <= now {
                        run.state = RunState::Queued;
                        run.runner = None;
                    }
                }
                RunState::Reporting { deadline } if deadline <= now => {
                    run.state = RunState::Finished;
                    run.result = Some(RunResult::unreported(
                        RunOutcome::ExecutorFailed,
                        NotWritten::ExecutorFailed,
                    ));
                }
                RunState::Queued
                | RunState::Reporting { .. }
                | RunState::Cancelled
                | RunState::TimedOut
                | RunState::Finished => {}
            }
        }
        Ok(())
    }

    async fn expire(&self, now: i64) -> Result<Vec<Job>, JobQueueError> {
        let mut timed_out = Vec::new();
        for job in lock(&self.jobs).held.values_mut() {
            let JobState::Running {
                lease_expires_at,
                deadline,
            } = job.state
            else {
                continue;
            };
            if deadline <= now {
                job.state = JobState::TimedOut;
                timed_out.push(job.clone());
            } else if lease_expires_at <= now {
                job.state = JobState::Queued;
                job.runner = None;
            }
        }
        Ok(timed_out)
    }

    async fn referenced(&self, repository: RepositoryId) -> Result<Referenced, JobQueueError> {
        let jobs = lock(&self.jobs);
        let mut referenced = Referenced {
            trees: jobs
                .held
                .values()
                .filter(|job| job.repository == repository)
                .filter_map(|job| job.output_tree)
                .collect(),
            ..Referenced::default()
        };
        for run in jobs.runs.values() {
            if run.request.repository != repository {
                continue;
            }
            referenced.files.extend(run.request.files.values().copied());
            referenced
                .trees
                .extend(run.request.caches.values().copied());
            if let Some(result) = &run.result {
                referenced.objects.extend(
                    result
                        .stdout
                        .iter()
                        .chain(&result.stderr)
                        .map(|stream| stream.address),
                );
                referenced.trees.extend(result.output_tree);
                referenced.files.extend(result.changes.values().filter_map(
                    |change| match change {
                        Change::File(file) => Some(*file),
                        Change::Deletion => None,
                    },
                ));
            }
        }
        Ok(referenced)
    }
}
