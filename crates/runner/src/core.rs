//! The runner's loop: claim jobs up to a limit, start each one's agent in an environment of its
//! own while heartbeating it until the environment is removed, report the job where the agent
//! could not, release it where the runner gives it up or its environment did not start in time,
//! and only once its environment is removed, drain on shutdown, and sweep the environments no
//! runner holds (ADR 0080, ADR 0096).

use std::convert::Infallible;
use std::future::{Future, pending};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use tokio::sync::watch;
use tokio::task::{JoinError, JoinSet};
use tokio::time::{Instant, MissedTickBehavior, interval, interval_at, sleep, sleep_until};
use tracing::Instrument;

use crate::check_executor;
use crate::driver::{Driver, DriverError, End, Ended, Environment, EnvironmentFile, Isolation};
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

/// How long past its job's timeout an environment may run before its backend ends it, where the
/// backend can: the server has ended the job by then, and the runner, if it lives, stopped it.
pub const DEADLINE_GRACE: Duration = Duration::from_secs(60);

/// How many times the runner asks whether the agent reported, once its environment ended.
const SETTLE_ATTEMPTS: u32 = 5;

/// The job agent's exit code where it could not fetch what its job needs from the job API before
/// the command, such as its secrets (ADR 0111), and so gives the job back unreported: the runner
/// releases it, as it does a job whose environment did not start, rather than report it failed.
const AGENT_GIVES_BACK: i32 = 75;

/// The pause before a failed stop or removal of an environment is asked again; each pause after
/// is twice the one before, up to [`RETRY_MOST`].
const RETRY_FIRST: Duration = Duration::from_secs(1);

/// The longest pause between two attempts to stop or remove an environment.
const RETRY_MOST: Duration = Duration::from_secs(60);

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
    /// How long a job's environment has to start before it is removed and its job released.
    pub start_timeout: Duration,
}

/// How the runner starts a job's agent (issue #447 item 18).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Agent {
    /// The image holding the agent, for a driver that makes environments from images.
    pub image: Option<String>,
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
            image: self.image.clone(),
            command: vec![self.command.clone()],
            variables,
            files,
            deadline: Some(job.timeout + DEADLINE_GRACE),
        }
    }
}

/// Claims and runs jobs as `options` say, one claim outstanding while fewer than
/// [`Options::max_jobs`] are held, and sweeps the environments of an isolating driver at start and
/// every [`SWEEP_EVERY`]. Once `shutdown` completes it claims no more, waits
/// [`Options::drain_timeout`] for the held jobs, then stops those left and releases each whose
/// environment it removes.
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
                            options.start_timeout,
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

/// The sending half of a request to stop a job's environment.
struct StopSignal(watch::Sender<bool>);

impl StopSignal {
    /// Asks for the environment to be stopped.
    fn send(&self) {
        self.0.send_replace(true);
    }
}

/// The receiving half of a stop request, which the job's task watches while its environment
/// starts and runs.
struct Stop(watch::Receiver<bool>);

impl Stop {
    /// A signal and the request it sends.
    fn channel() -> (StopSignal, Self) {
        let (sender, receiver) = watch::channel(false);
        (StopSignal(sender), Self(receiver))
    }

    /// Waits until a stop is requested. Where the signal is dropped without one, never returns.
    async fn requested(&mut self) {
        loop {
            if *self.0.borrow_and_update() {
                return;
            }
            if self.0.changed().await.is_err() {
                pending::<()>().await;
            }
        }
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
    start_timeout: Duration,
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
    let (signal, mut stop) = Stop::channel();
    let stopping = Mutex::new(None);
    let (lost, _) = watch::channel(false);
    // One heartbeat for the job's whole stay: while its environment starts and runs, and on until
    // the environment is removed, however long that takes, so that its lease holds meanwhile.
    let heartbeats = keep_alive(source.as_ref(), &job, &signal, &stopping, &lost);
    tokio::pin!(heartbeats);
    let ran = {
        let watched = drive(driver.as_ref(), &environment, start_timeout, &mut stop)
            .instrument(tracing::info_span!("environment"));
        tokio::select! {
            ran = watched => ran,
            never = &mut heartbeats => match never {},
            never = give_up(&mut abandon, &signal, &stopping) => match never {},
        }
    };
    let stopping = *stopping.lock().unwrap_or_else(PoisonError::into_inner);
    let finished = async {
        let outcome = outcome(source.as_ref(), &job, ran, stopping, start_timeout).await;
        finish(
            source.as_ref(),
            driver.as_ref(),
            &job,
            &environment.name,
            outcome,
            &mut abandon,
            lost.subscribe(),
        )
        .await;
    };
    tokio::select! {
        () = finished => {}
        never = &mut heartbeats => match never {},
    }
}

/// What the runner tells the server of `job`, from how far its environment got and why the runner
/// stopped it.
async fn outcome(
    source: &dyn JobSource,
    job: &Job,
    ran: Ran,
    stopping: Option<Stopping>,
    start_timeout: Duration,
) -> Outcome {
    match (ran, stopping) {
        // An environment that ended by itself is reported, even where the drain gave it up.
        (Ran::Ended(Ok(ended)), _) if ended.end != End::Stopped => {
            match settle(source, job, &ended).await {
                Settled::Report(report) => Outcome::Report(report),
                Settled::GivenBack => Outcome::Release,
                Settled::Reported => Outcome::Forget,
            }
        }
        (_, Some(Stopping::Released)) => Outcome::Release,
        (Ran::NotStarted, None) => {
            eprintln!(
                "job {}: its environment did not start within {} s",
                job.id,
                start_timeout.as_secs()
            );
            Outcome::Release
        }
        (Ran::Ended(Err(error)), _) => Outcome::Report(Report {
            status: Status::Failed,
            output: error.to_string(),
        }),
        (_, Some(Stopping::Asked(reason))) => Outcome::Report(stopped(reason)),
        (_, Some(Stopping::NotHeld) | None) => Outcome::Forget,
    }
}

/// Removes `job`'s environment `name` and tells the server `outcome`. A job to be released is
/// released only once its environment is removed, the removal asked again until it is, so that no
/// other runner runs the job beside an environment still running it; where the drain gives up on
/// the job or the server no longer holds it first, the job is not released and its lease lapses.
/// A job whose end is reported, or that is forgotten, is told after one removal, and an
/// environment that removal left is the sweep's.
async fn finish(
    source: &dyn JobSource,
    driver: &dyn Driver,
    job: &Job,
    name: &str,
    outcome: Outcome,
    abandon: &mut watch::Receiver<bool>,
    mut lost: watch::Receiver<bool>,
) {
    match outcome {
        Outcome::Release => {
            if removed(driver, job, name, abandon, &mut lost).await {
                eprintln!("job {} released", job.id);
                if let Err(error) = source.release(job.id).await {
                    eprintln!("job {}: releasing failed: {error}", job.id);
                }
            } else {
                eprintln!(
                    "job {}: its environment was not removed, so it is not released; its lease \
                     lapses",
                    job.id
                );
            }
        }
        Outcome::Report(report) => {
            remove_once(driver, job, name).await;
            eprintln!("job {} ended: {:?}", job.id, report.status);
            if let Err(error) = source.report(job, &report).await {
                eprintln!("job {}: reporting failed: {error}", job.id);
            }
        }
        Outcome::Forget => {
            remove_once(driver, job, name).await;
            eprintln!("job {} ended", job.id);
        }
    }
}

/// Removes the environment `name` of `job` once, and leaves one that remains to the sweep.
async fn remove_once(driver: &dyn Driver, job: &Job, name: &str) {
    if let Err(error) = driver.remove(name).await {
        eprintln!(
            "job {}: removing its environment failed, so what is left is the sweep's: {error}",
            job.id
        );
    }
}

/// Removes the environment `name` of `job`, asking again after each failure once a pause has
/// passed, and returns whether it was removed: not where the drain gives up on the job or the
/// server no longer holds it before an attempt succeeds.
async fn removed(
    driver: &dyn Driver,
    job: &Job,
    name: &str,
    abandon: &mut watch::Receiver<bool>,
    lost: &mut watch::Receiver<bool>,
) -> bool {
    let mut pause = RETRY_FIRST;
    loop {
        match driver.remove(name).await {
            Ok(()) => return true,
            Err(error) => eprintln!("job {}: removing its environment failed: {error}", job.id),
        }
        tokio::select! {
            () = sleep(pause) => {}
            () = set(abandon) => return false,
            () = set(lost) => return false,
        }
        pause = (pause * 2).min(RETRY_MOST);
    }
}

/// Waits until `flag` is set, or forever where its sender is gone without setting it.
async fn set(flag: &mut watch::Receiver<bool>) {
    if flag.wait_for(|set| *set).await.is_err() {
        pending::<()>().await;
    }
}

/// How far a job's environment got.
enum Ran {
    /// It did not start within the start timeout, or a stop came before it started.
    NotStarted,
    /// It started, or could not, and this is how it ended.
    Ended(Result<Ended, DriverError>),
}

/// Starts `environment` within `start_timeout`, waits for its end, and asks the driver to stop it
/// once `stop` is requested. A stop requested before the start completes abandons the start.
async fn drive(
    driver: &dyn Driver,
    environment: &Environment,
    start_timeout: Duration,
    stop: &mut Stop,
) -> Ran {
    let started = tokio::select! {
        started = tokio::time::timeout(start_timeout, driver.start(environment)) => started,
        () = stop.requested() => return Ran::NotStarted,
    };
    match started {
        Err(_elapsed) => return Ran::NotStarted,
        Ok(Err(error)) => return Ran::Ended(Err(error)),
        Ok(Ok(())) => {}
    }
    let waiting = driver.wait(&environment.name);
    tokio::pin!(waiting);
    tokio::select! {
        ended = &mut waiting => return Ran::Ended(ended),
        () = stop.requested() => {}
    }
    tokio::select! {
        ended = waiting => Ran::Ended(ended),
        never = stop_until_asked(driver, &environment.name) => match never {},
    }
}

/// Asks the driver to stop the environment `name`, asking again after each failure once a pause
/// has passed, and then waits forever: the environment's end is the wait's.
async fn stop_until_asked(driver: &dyn Driver, name: &str) -> Infallible {
    let mut pause = RETRY_FIRST;
    while let Err(error) = driver.stop(name).await {
        eprintln!("environment {name}: stopping failed: {error}");
        sleep(pause).await;
        pause = (pause * 2).min(RETRY_MOST);
    }
    pending().await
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

/// Removes the driver's job environments whose jobs no runner holds, and the environments of
/// checks whose time has passed (see [`check_executor::left_over`]). An environment of another
/// name is not the runner's, and is left.
async fn sweep(source: &dyn JobSource, driver: &dyn Driver) {
    let names = match driver.list().await {
        Ok(names) => names,
        Err(error) => return eprintln!("sweep: listing environments failed: {error}"),
    };
    let now = check_executor::seconds(SystemTime::now());
    for name in names
        .iter()
        .filter(|name| check_executor::left_over(name, now))
    {
        eprintln!("sweep: removing {name}, which its check left");
        if let Err(error) = driver.remove(name).await {
            eprintln!("sweep: removing {name} failed: {error}");
        }
    }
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

/// What becomes of a job whose environment ended by itself.
enum Settled {
    /// Its agent reported it, or the server no longer holds it: nothing is told.
    Reported,
    /// Its agent gave it back before the command: it is released.
    GivenBack,
    /// Its agent ended without a report: this is reported.
    Report(Report),
}

/// What the runner tells once `job`'s environment ended by itself: nothing where its agent
/// reported, a release where the agent gave the job back before its command, and otherwise that
/// the agent ended without a report, with the end of its log.
async fn settle(source: &dyn JobSource, job: &Job, ended: &Ended) -> Settled {
    let mut attempts = 0;
    loop {
        attempts += 1;
        match source.heartbeat(job.id).await {
            Ok(Heartbeat::Ended) | Err(SourceError::NotHeld) => return Settled::Reported,
            Ok(Heartbeat::Stop(reason)) => return Settled::Report(stopped(reason)),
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
    if ended.end == End::Exited(AGENT_GIVES_BACK) {
        eprintln!(
            "job {}: the job agent could not fetch what the job needs and gave it back",
            job.id
        );
        return Settled::GivenBack;
    }
    let end = match ended.end {
        End::Exited(code) => format!("exited with code {code}"),
        End::Signalled(signal) => format!("was ended by signal {signal}"),
        End::Stopped => "was stopped".to_owned(),
        End::Terminated => "was ended by the executor".to_owned(),
    };
    let end = match &ended.reason {
        Some(reason) => format!("{end} ({reason})"),
        None => end,
    };
    Settled::Report(Report {
        status: Status::Failed,
        output: format!(
            "the job agent {end} without reporting the job\n{}",
            ended.log
        ),
    })
}

/// Heartbeats for as long as it is polled, and stops the environment where the server asks or no
/// longer holds the job; sets `lost` once the server no longer holds it.
async fn keep_alive(
    source: &dyn JobSource,
    job: &Job,
    signal: &StopSignal,
    stopping: &Mutex<Option<Stopping>>,
    lost: &watch::Sender<bool>,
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
                lost.send_replace(true);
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
