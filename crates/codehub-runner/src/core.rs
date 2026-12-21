//! The runner's loop: claim jobs up to a limit, start each one's agent in an environment of its
//! own while heartbeating it, report the job where the agent could not, release it where the
//! runner gives it up, drain on shutdown, and sweep the environments no runner holds (ADR 0080,
//! ADR 0096).

use std::convert::Infallible;
use std::future::{Future, pending};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::{JoinError, JoinSet};
use tokio::time::{Instant, MissedTickBehavior, interval, interval_at, sleep, sleep_until};
use tracing::Instrument;

use crate::driver::{
    Driver, End, Ended, Environment, EnvironmentFile, Isolation, Stop, StopSignal,
};
use crate::job_source::{
    Heartbeat, Job, JobId, JobKind, JobSource, Report, SourceError, Status, StopReason,
};

/// How long the runner waits after a failed claim before it claims again.
pub const RETRY_PAUSE: Duration = Duration::from_secs(5);

/// How often the runner sweeps the environments of an isolating driver.
pub const SWEEP_EVERY: Duration = Duration::from_secs(60);

/// What the runner names a job's environment: `job-` and the job's number, by which the sweep
/// knows the job.
const ENVIRONMENT_PREFIX: &str = "job-";

/// The shortest time between two heartbeats, whatever the server asks.
const MIN_HEARTBEAT: Duration = Duration::from_secs(1);

/// How many times the runner asks whether the agent reported, once its environment ended.
const SETTLE_ATTEMPTS: u32 = 5;

/// How many jobs the runner takes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// One claim: run the job it returns, if any, and stop.
    Once,
    /// Claim for as long as the process lives.
    Forever,
}

/// How the loop claims and drains.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Options {
    /// How many claims the runner makes.
    pub mode: Mode,
    /// The most jobs held at once.
    pub max_jobs: NonZeroUsize,
    /// How long held jobs have to end once shutdown is asked, before they are stopped and
    /// released.
    pub drain_timeout: Duration,
}

/// How the runner starts a job's agent (issue #447 item 18).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Agent {
    /// The agent's program, as the driver runs it.
    pub command: String,
    /// The server's URL as the job's environment reaches it, in `CODEHUB_SERVER`.
    pub server: String,
    /// Where the environment holds the job token, in `CODEHUB_JOB_TOKEN_FILE`; where none,
    /// the token goes in `CODEHUB_JOB_TOKEN`.
    pub token_file: Option<PathBuf>,
}

impl Agent {
    /// The environment that runs `job`'s agent.
    #[must_use]
    pub fn environment(&self, job: &Job) -> Environment {
        let mut variables = vec![
            ("CODEHUB_SERVER".to_owned(), self.server.clone()),
            ("CODEHUB_JOB".to_owned(), job.id.to_string()),
        ];
        let mut files = Vec::new();
        match &self.token_file {
            Some(path) => {
                variables.push((
                    "CODEHUB_JOB_TOKEN_FILE".to_owned(),
                    path.display().to_string(),
                ));
                files.push(EnvironmentFile {
                    path: path.clone(),
                    bytes: job.token.clone().into_bytes(),
                    mode: 0o600,
                });
            }
            None => variables.push(("CODEHUB_JOB_TOKEN".to_owned(), job.token.clone())),
        }
        Environment {
            name: format!("{ENVIRONMENT_PREFIX}{}", job.id),
            command: vec![self.command.clone()],
            variables,
            files,
        }
    }
}

/// Claims and runs jobs as `options` say, one claim outstanding while fewer than
/// [`Options::max_jobs`] are held, and sweeps the environments of an isolating driver at start and
/// every [`SWEEP_EVERY`]. Once `shutdown` completes it claims no more, waits
/// [`Options::drain_timeout`] for the held jobs, then stops those left and releases them.
///
/// # Errors
///
/// A [`SourceError`] where a claim failed in [`Mode::Once`]. In [`Mode::Forever`] a failed claim
/// is logged and tried again after [`RETRY_PAUSE`], and the function returns only after
/// `shutdown`, once no job is held.
pub async fn run(
    source: Arc<dyn JobSource>,
    driver: Arc<dyn Driver>,
    agent: &Agent,
    options: Options,
    shutdown: impl Future<Output = ()>,
) -> Result<(), SourceError> {
    tokio::select! {
        result = serve(&source, &driver, agent, options, shutdown) => result,
        never = sweep_forever(source.as_ref(), driver.as_ref()) => match never {},
    }
}

type Claim<'a> = Pin<Box<dyn Future<Output = Result<Option<Job>, SourceError>> + Send + 'a>>;

async fn serve(
    source: &Arc<dyn JobSource>,
    driver: &Arc<dyn Driver>,
    agent: &Agent,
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
                        let environment = agent.environment(&job);
                        let run = run_job(
                            Arc::clone(source),
                            Arc::clone(driver),
                            job,
                            environment,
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

/// Why the runner stopped a job's environment.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stopping {
    /// The server asked, for this reason.
    Asked(StopReason),
    /// The server no longer holds the job.
    NotHeld,
    /// The drain gave up on the job, which goes back to the queue.
    Released,
}

/// What the runner tells the server once a job's environment is gone.
enum Outcome {
    /// How the job ended.
    Report(Report),
    /// That it gives the job back.
    Release,
    /// Nothing.
    Forget,
}

async fn run_job(
    source: Arc<dyn JobSource>,
    driver: Arc<dyn Driver>,
    job: Job,
    environment: Environment,
    mut abandon: watch::Receiver<bool>,
) {
    match &job.kind {
        JobKind::Run { draft } => eprintln!(
            "job {} started: run in draft {draft} of {} in repository {}",
            job.id, job.organisation, job.repository
        ),
        JobKind::Check { check, changeset } => eprintln!(
            "job {} started: {check} check {changeset} of {} in repository {}",
            job.id, job.organisation, job.repository
        ),
    }
    let (signal, stop) = Stop::channel();
    let stopping = Mutex::new(None);
    let running = driver
        .run(&environment, stop)
        .instrument(tracing::info_span!("environment"));
    tokio::pin!(running);
    let result = tokio::select! {
        result = &mut running => result,
        never = keep_alive(source.as_ref(), &job, &signal, &stopping) => match never {},
        never = give_up(&mut abandon, &signal, &stopping) => match never {},
    };
    let stopping = *stopping.lock().unwrap_or_else(PoisonError::into_inner);
    let outcome = match (result, stopping) {
        // An environment that ended by itself is reported, even where the drain gave it up.
        (Ok(ended), _) if ended.end != End::Stopped => {
            match settle(source.as_ref(), &job, &ended).await {
                Some(report) => Outcome::Report(report),
                None => Outcome::Forget,
            }
        }
        (_, Some(Stopping::Released)) => Outcome::Release,
        (Err(error), _) => Outcome::Report(Report {
            status: Status::Failed,
            output: error.to_string(),
        }),
        (Ok(_), Some(Stopping::Asked(reason))) => Outcome::Report(stopped(reason)),
        (Ok(_), Some(Stopping::NotHeld) | None) => Outcome::Forget,
    };
    match outcome {
        Outcome::Report(report) => {
            eprintln!("job {} ended: {:?}", job.id, report.status);
            if let Err(error) = source.report(&job, &report).await {
                eprintln!("job {}: reporting failed: {error}", job.id);
            }
        }
        Outcome::Release => {
            eprintln!("job {} released", job.id);
            if let Err(error) = source.release(job.id).await {
                eprintln!("job {}: releasing failed: {error}", job.id);
            }
        }
        Outcome::Forget => eprintln!("job {} ended", job.id),
    }
}

/// Stops the environment once the drain gives up on the running jobs, and then waits forever.
async fn give_up(
    abandon: &mut watch::Receiver<bool>,
    signal: &StopSignal,
    stopping: &Mutex<Option<Stopping>>,
) -> Infallible {
    if abandon.wait_for(|abandon| *abandon).await.is_ok() {
        stopping
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert(Stopping::Released);
        signal.send();
    }
    pending().await
}

/// Sweeps at start and every [`SWEEP_EVERY`]; a driver that isolates nothing has nothing to sweep.
async fn sweep_forever(source: &dyn JobSource, driver: &dyn Driver) -> Infallible {
    if driver.isolation() == Isolation::None {
        pending::<()>().await;
    }
    let mut ticks = interval(SWEEP_EVERY);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        sweep(source, driver).await;
    }
}

/// Removes the driver's job environments whose jobs no runner holds. An environment of another
/// name is not the runner's, and is left.
async fn sweep(source: &dyn JobSource, driver: &dyn Driver) {
    let names = match driver.list().await {
        Ok(names) => names,
        Err(error) => return eprintln!("sweep: listing environments failed: {error}"),
    };
    let jobs: Vec<(JobId, String)> = names
        .into_iter()
        .filter_map(|name| {
            let id = name.strip_prefix(ENVIRONMENT_PREFIX)?.parse().ok()?;
            Some((JobId::new(id), name))
        })
        .collect();
    if jobs.is_empty() {
        return;
    }
    let ids: Vec<JobId> = jobs.iter().map(|(id, _)| *id).collect();
    let held = match source.held(&ids).await {
        Ok(held) => held,
        Err(error) => return eprintln!("sweep: asking which jobs are held failed: {error}"),
    };
    for (job, name) in jobs.into_iter().filter(|(job, _)| !held.contains(job)) {
        eprintln!("sweep: removing the environment of job {job}, which no runner holds");
        if let Err(error) = driver.remove(&name).await {
            eprintln!("sweep: removing {name} failed: {error}");
        }
    }
}

fn stopped(reason: StopReason) -> Report {
    Report {
        status: match reason {
            StopReason::TimedOut => Status::TimedOut,
            StopReason::Cancelled => Status::Cancelled,
        },
        output: String::new(),
    }
}

/// What the runner reports once `job`'s environment ended by itself: nothing where its agent
/// reported, and otherwise that the agent ended without a report, with the end of its log.
async fn settle(source: &dyn JobSource, job: &Job, ended: &Ended) -> Option<Report> {
    let mut attempts = 0;
    loop {
        attempts += 1;
        match source.heartbeat(job.id).await {
            Ok(Heartbeat::Ended) | Err(SourceError::NotHeld) => return None,
            Ok(Heartbeat::Stop(reason)) => return Some(stopped(reason)),
            Ok(Heartbeat::Continue) => break,
            Err(error) if attempts < SETTLE_ATTEMPTS => {
                eprintln!("job {}: heartbeat failed: {error}", job.id);
                tokio::time::sleep(MIN_HEARTBEAT).await;
            }
            Err(error) => {
                eprintln!("job {}: heartbeat failed: {error}", job.id);
                break;
            }
        }
    }
    let end = match ended.end {
        End::Exited(code) => format!("exited with code {code}"),
        End::Signalled(signal) => format!("was ended by signal {signal}"),
        End::Stopped => "was stopped".to_owned(),
    };
    Some(Report {
        status: Status::Failed,
        output: format!(
            "the job agent {end} without reporting the job\n{}",
            ended.log
        ),
    })
}

/// Heartbeats for as long as it is polled, and stops the environment where the server asks or no
/// longer holds the job.
async fn keep_alive(
    source: &dyn JobSource,
    job: &Job,
    signal: &StopSignal,
    stopping: &Mutex<Option<Stopping>>,
) -> Infallible {
    let every = job.heartbeat_interval.max(MIN_HEARTBEAT);
    let mut ticks = interval_at(tokio::time::Instant::now() + every, every);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let why = match source.heartbeat(job.id).await {
            // An agent that reported is on its way out; its environment ends by itself.
            Ok(Heartbeat::Continue | Heartbeat::Ended) => continue,
            Ok(Heartbeat::Stop(reason)) => Stopping::Asked(reason),
            Err(SourceError::NotHeld) => {
                eprintln!("job {}: the server no longer holds it; stopping", job.id);
                Stopping::NotHeld
            }
            Err(error) => {
                eprintln!("job {}: heartbeat failed: {error}", job.id);
                continue;
            }
        };
        stopping
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert(why);
        signal.send();
    }
}

#[cfg(test)]
mod tests;
