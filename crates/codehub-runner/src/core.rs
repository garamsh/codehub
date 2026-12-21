//! The runner's loop: claim a job, start its agent in an environment while heartbeating, and
//! report the job where the agent could not (ADR 0096).

use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::time::{MissedTickBehavior, interval_at};
use tracing::Instrument;

use crate::driver::{Driver, End, Ended, Environment, EnvironmentFile, Stop, StopSignal};
use crate::job_source::{
    Heartbeat, Job, JobKind, JobSource, Report, SourceError, Status, StopReason,
};

/// How long the runner waits after a failed claim before it claims again.
pub const RETRY_PAUSE: Duration = Duration::from_secs(5);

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
            name: format!("job-{}", job.id),
            command: vec![self.command.clone()],
            variables,
            files,
        }
    }
}

/// Claims and runs jobs as `mode` says.
///
/// # Errors
///
/// A [`SourceError`] where a claim failed in [`Mode::Once`]. In [`Mode::Forever`] a failed claim
/// is logged and tried again after [`RETRY_PAUSE`], and the function does not return.
pub async fn run(
    source: &dyn JobSource,
    driver: &dyn Driver,
    agent: &Agent,
    mode: Mode,
) -> Result<(), SourceError> {
    loop {
        match source.claim().await {
            Ok(Some(job)) => {
                let span = tracing::info_span!("job", job.id = job.id.value());
                run_job(source, driver, agent, &job).instrument(span).await;
            }
            Ok(None) => {}
            Err(error) if mode == Mode::Once => return Err(error),
            Err(error) => {
                eprintln!("claim failed: {error}");
                tokio::time::sleep(RETRY_PAUSE).await;
            }
        }
        if mode == Mode::Once {
            return Ok(());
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
}

async fn run_job(source: &dyn JobSource, driver: &dyn Driver, agent: &Agent, job: &Job) {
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
    let environment = agent.environment(job);
    let (signal, stop) = Stop::channel();
    let stopping = Mutex::new(None);
    let running = driver
        .run(&environment, stop)
        .instrument(tracing::info_span!("environment"));
    tokio::pin!(running);
    let result = tokio::select! {
        result = &mut running => result,
        never = keep_alive(source, job, &signal, &stopping) => match never {},
    };
    let stopping = *stopping.lock().unwrap_or_else(PoisonError::into_inner);
    let report = match result {
        Err(error) => Some(Report {
            status: Status::Failed,
            output: error.to_string(),
        }),
        Ok(Ended {
            end: End::Stopped, ..
        }) => match stopping {
            Some(Stopping::Asked(reason)) => Some(stopped(reason)),
            Some(Stopping::NotHeld) | None => None,
        },
        Ok(ended) => settle(source, job, &ended).await,
    };
    let Some(report) = report else {
        eprintln!("job {} ended", job.id);
        return;
    };
    eprintln!("job {} ended: {:?}", job.id, report.status);
    if let Err(error) = source.report(job, &report).await {
        eprintln!("job {}: reporting failed: {error}", job.id);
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
