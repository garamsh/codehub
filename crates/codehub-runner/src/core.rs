//! The runner's loop: claim jobs up to a limit, run each in its own environment while
//! heartbeating it, report or release it, drain on shutdown, and sweep the environments no runner
//! holds (ADR 0077, ADR 0080).

use std::convert::Infallible;
use std::future::{Future, pending};
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::{JoinError, JoinSet};
use tokio::time::{
    Instant, MissedTickBehavior, interval, interval_at, sleep, sleep_until, timeout,
};
use tracing::Instrument;

use crate::executor::{End, Execution, Executor, ExecutorError, Isolation};
use crate::job_source::{
    Heartbeat, Job, JobSource, Produced, Report, SourceError, Status, StopReason,
};

/// How long the runner waits after a failed claim before it claims again.
pub const RETRY_PAUSE: Duration = Duration::from_secs(5);

/// How often the runner sweeps the environments of an isolating driver.
pub const SWEEP_EVERY: Duration = Duration::from_secs(60);

/// The shortest time between two heartbeats, whatever the server asks.
const MIN_HEARTBEAT: Duration = Duration::from_secs(1);

/// How many jobs the runner takes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// One claim: run the job it returns, if any, and stop.
    Once,
    /// Claim for as long as the process lives.
    Forever,
}

/// How the loop claims and drains.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// How many claims the runner makes.
    pub mode: Mode,
    /// The most jobs held at once.
    pub max_jobs: NonZeroUsize,
    /// How long running jobs have to end after shutdown is asked, before they are released.
    pub drain_timeout: Duration,
}

/// Claims and runs jobs as `options` say, one claim outstanding while fewer than
/// [`Options::max_jobs`] are held. Once `shutdown` completes it claims no more, waits
/// [`Options::drain_timeout`] for the held jobs, then stops those left and releases them.
///
/// # Errors
///
/// A [`SourceError`] where a claim failed in [`Mode::Once`]. In [`Mode::Forever`] a failed claim
/// is logged and tried again after [`RETRY_PAUSE`], and the function returns only after
/// `shutdown`.
pub async fn run(
    source: Arc<dyn JobSource>,
    executor: Arc<dyn Executor>,
    options: Options,
    shutdown: impl Future<Output = ()>,
) -> Result<(), SourceError> {
    tokio::select! {
        result = serve(&source, &executor, options, shutdown) => result,
        never = sweep_forever(source.as_ref(), executor.as_ref()) => match never {},
    }
}

type Claim<'a> = Pin<Box<dyn Future<Output = Result<Option<Job>, SourceError>> + Send + 'a>>;

async fn serve(
    source: &Arc<dyn JobSource>,
    executor: &Arc<dyn Executor>,
    options: Options,
    shutdown: impl Future<Output = ()>,
) -> Result<(), SourceError> {
    tokio::pin!(shutdown);
    let (abandon, _) = watch::channel(false);
    let mut jobs = JoinSet::new();
    // Kept across turns of the loop: a job that ends does not cancel the claim in flight.
    let mut claim: Option<Claim<'_>> = None;
    let mut pause = Duration::ZERO;
    let mut claiming = true;
    let mut draining = false;
    let mut deadline = None;
    while claiming || !jobs.is_empty() {
        if claiming && claim.is_none() && jobs.len() < options.max_jobs.get() {
            let (source, after) = (source.as_ref(), std::mem::take(&mut pause));
            claim = Some(Box::pin(async move {
                sleep(after).await;
                source.claim().await
            }));
        }
        tokio::select! {
            () = &mut shutdown, if !draining => {
                eprintln!("shutting down: waiting for {} jobs", jobs.len());
                draining = true;
                claiming = false;
                claim = None;
                deadline = Some(Instant::now() + options.drain_timeout);
            }
            () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                eprintln!("the drain timeout passed: releasing {} jobs", jobs.len());
                abandon.send_replace(true);
                deadline = None;
            }
            Some(ended) = jobs.join_next() => log_lost(ended),
            claimed = async {
                match claim.as_mut() {
                    Some(claim) => claim.await,
                    None => pending().await,
                }
            } => {
                claim = None;
                claiming = options.mode == Mode::Forever;
                match claimed {
                    Ok(Some(job)) => {
                        let span = tracing::info_span!("job", job.id = job.id.value());
                        let run = run_job(
                            Arc::clone(source),
                            Arc::clone(executor),
                            job,
                            abandon.subscribe(),
                        );
                        jobs.spawn(run.instrument(span));
                    }
                    Ok(None) => {}
                    Err(error) if options.mode == Mode::Once => return Err(error),
                    Err(error) => {
                        eprintln!("claim failed: {error}");
                        pause = RETRY_PAUSE;
                    }
                }
            }
        }
    }
    Ok(())
}

/// A job's task that panicked leaves its job to lapse on the server.
fn log_lost(ended: Result<(), JoinError>) {
    if let Err(error) = ended {
        eprintln!("a job's task failed: {error}");
    }
}

/// What the server told the runner about a job it holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Told {
    /// Stop the job.
    Stop(StopReason),
    /// The job has ended already.
    Ended,
}

/// What the runner says about a job once its environment is gone.
enum Outcome {
    /// How it ended.
    Report(Result<Execution, ExecutorError>),
    /// It is given back.
    Release,
    /// Nothing: the server has ended it.
    Forget,
}

async fn run_job(
    source: Arc<dyn JobSource>,
    executor: Arc<dyn Executor>,
    job: Job,
    mut abandon: watch::Receiver<bool>,
) {
    match &job.run {
        Some(run) => eprintln!(
            "job {} started: run in draft {} of {} in repository {}",
            job.id, run.draft, job.organisation, job.repository
        ),
        None => eprintln!(
            "job {} started: {} check {} of {} in repository {}",
            job.id, job.check, job.changeset, job.organisation, job.repository
        ),
    }
    let (tell, mut told) = watch::channel(None);
    let ran = async {
        let outcome = drive(executor.as_ref(), &job, &mut told, &mut abandon)
            .instrument(tracing::info_span!("execute"))
            .await;
        if let Err(error) = executor.remove(job.id).await {
            eprintln!("job {}: removing its environment failed: {error}", job.id);
        }
        outcome
    };
    let mut outcome = tokio::select! {
        outcome = ran => outcome,
        never = keep_alive(source.as_ref(), &job, &tell) => match never {},
    };
    // Whatever speaks for an isolated job may have reported it since the last heartbeat.
    if matches!(outcome, Outcome::Report(_))
        && executor.isolation() != Isolation::None
        && source.heartbeat(job.id).await == Ok(Heartbeat::Ended)
    {
        outcome = Outcome::Forget;
    }
    match outcome {
        Outcome::Report(result) => {
            let report = report_of(&job, result);
            eprintln!("job {} ended: {:?}", job.id, report.status);
            if let Err(error) = source.report(job.id, &report).await {
                eprintln!("job {}: reporting failed: {error}", job.id);
            }
        }
        Outcome::Release => {
            eprintln!("job {} released", job.id);
            if let Err(error) = source.release(job.id).await {
                eprintln!("job {}: releasing failed: {error}", job.id);
            }
        }
        Outcome::Forget => eprintln!("job {} has ended on the server", job.id),
    }
}

/// Starts the job's environment and waits for it to end, stopping it as the server or the drain
/// asks.
async fn drive(
    executor: &dyn Executor,
    job: &Job,
    told: &mut watch::Receiver<Option<Told>>,
    abandon: &mut watch::Receiver<bool>,
) -> Outcome {
    let started = tokio::select! {
        biased;
        next = next_told(told) => return match next {
            Told::Stop(reason) => Outcome::Report(Ok(stopped_before_start(reason))),
            Told::Ended => Outcome::Forget,
        },
        () = abandoned(abandon) => return Outcome::Release,
        started = timeout(executor.start_timeout(), executor.start(job)) => started,
    };
    let mut environment = match started {
        Ok(Ok(environment)) => environment,
        Ok(Err(error)) => return Outcome::Report(Err(error)),
        Err(_) => {
            eprintln!("job {}: its environment did not start in time", job.id);
            return Outcome::Release;
        }
    };
    let mut released = false;
    let mut ended = false;
    loop {
        tokio::select! {
            // An environment that has already ended is reported, not abandoned.
            biased;
            result = environment.wait() => {
                return if ended {
                    Outcome::Forget
                } else if released {
                    Outcome::Release
                } else {
                    Outcome::Report(result)
                };
            }
            next = next_told(told) => match next {
                Told::Stop(reason) => environment.stop(reason).await,
                Told::Ended => {
                    ended = true;
                    environment.stop(StopReason::Cancelled).await;
                }
            },
            () = abandoned(abandon), if !released => {
                released = true;
                environment.stop(StopReason::Cancelled).await;
            }
        }
    }
}

fn stopped_before_start(reason: StopReason) -> Execution {
    Execution {
        end: End::Stopped(reason),
        output: String::new(),
        produced: Produced::default(),
        objects: None,
        run: None,
    }
}

/// Waits until the server tells something new. Cancel safe.
async fn next_told(told: &mut watch::Receiver<Option<Told>>) -> Told {
    while told.changed().await.is_ok() {
        if let Some(next) = *told.borrow_and_update() {
            return next;
        }
    }
    pending().await
}

/// Waits until the drain gives up on the running jobs. Cancel safe.
async fn abandoned(abandon: &mut watch::Receiver<bool>) {
    if abandon.wait_for(|abandon| *abandon).await.is_err() {
        pending::<()>().await;
    }
}

/// Heartbeats for as long as it is polled, and passes on what the server tells.
async fn keep_alive(
    source: &dyn JobSource,
    job: &Job,
    tell: &watch::Sender<Option<Told>>,
) -> Infallible {
    let every = job.heartbeat_interval.max(MIN_HEARTBEAT);
    let mut ticks = interval_at(Instant::now() + every, every);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let say = |next: Told| {
        tell.send_if_modified(|told| told.replace(next) != Some(next));
    };
    loop {
        ticks.tick().await;
        match source.heartbeat(job.id).await {
            Ok(Heartbeat::Continue) => {}
            Ok(Heartbeat::Stop(reason)) => say(Told::Stop(reason)),
            Ok(Heartbeat::Ended) => {
                say(Told::Ended);
                pending::<()>().await;
            }
            Err(SourceError::NotHeld) => {
                eprintln!("job {}: the server no longer holds it; stopping", job.id);
                say(Told::Stop(StopReason::Cancelled));
                pending::<()>().await;
            }
            Err(error) => eprintln!("job {}: heartbeat failed: {error}", job.id),
        }
    }
}

/// Sweeps at start and every [`SWEEP_EVERY`]; a driver that isolates nothing has nothing to sweep.
async fn sweep_forever(source: &dyn JobSource, executor: &dyn Executor) -> Infallible {
    let isolating = executor.isolation() != Isolation::None;
    let mut ticks = interval(SWEEP_EVERY);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if isolating {
            sweep(source, executor).await;
        }
    }
}

/// Removes the pool's environments whose jobs no runner holds.
async fn sweep(source: &dyn JobSource, executor: &dyn Executor) {
    let jobs = match executor.list().await {
        Ok(jobs) if jobs.is_empty() => return,
        Ok(jobs) => jobs,
        Err(error) => return eprintln!("sweep: listing environments failed: {error}"),
    };
    let held = match source.held(&jobs).await {
        Ok(held) => held,
        Err(error) => return eprintln!("sweep: asking which jobs are held failed: {error}"),
    };
    for job in jobs.into_iter().filter(|job| !held.contains(job)) {
        eprintln!("sweep: removing the environment of job {job}, which no runner holds");
        if let Err(error) = executor.remove(job).await {
            eprintln!("job {job}: removing its environment failed: {error}");
        }
    }
}

fn report_of(job: &Job, result: Result<Execution, ExecutorError>) -> Report {
    let is_run = job.run.is_some();
    match result {
        Ok(Execution {
            end,
            output,
            produced,
            objects,
            run,
        }) => {
            let (status, exit_code) = match end {
                End::Exited(0) => (Status::Passed, Some(0)),
                End::Exited(code) => (Status::Failed, Some(code)),
                End::Signalled => (Status::Failed, None),
                End::Stopped(StopReason::TimedOut) => (Status::TimedOut, None),
                End::Stopped(StopReason::Cancelled) => (Status::Cancelled, None),
            };
            // A run's files count whatever the exit code; a check's only when it passed.
            let kept = status == Status::Passed || (is_run && exit_code.is_some());
            Report {
                status,
                exit_code,
                output,
                produced: if kept { produced } else { Produced::default() },
                objects,
                run: is_run.then(|| run.unwrap_or_default()),
            }
        }
        Err(error) => {
            if is_run {
                eprintln!("job {}: the executor failed: {error}", job.id);
            }
            Report {
                status: Status::Failed,
                exit_code: None,
                output: error.to_string(),
                produced: Produced::default(),
                objects: None,
                run: is_run.then(Default::default),
            }
        }
    }
}

#[cfg(test)]
mod tests;
