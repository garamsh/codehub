//! The job agent (ADR 0077): what an isolating driver's environment runs. It describes one job
//! through the job API, runs its command as the host driver does, uploads what the object store
//! lacks, reports the end, and never contacts the runner.

mod api;
mod description;

use std::process::ExitCode;
use std::time::Duration;

use tokio::time::Instant;

use crate::config::{DEFAULT_OBJECT_CACHE_SIZE, RunJob};
use crate::executor::{End, Execution, Executor, ExecutorError, Stop};
use crate::host::HostExecutor;
use crate::job_source::{Job, JobId};
use crate::run_job::api::JobApi;
use crate::token::TokenSource;

/// The exit code where the command did not run, which no end of the command gives.
const NOT_STARTED_CODE: u8 = 125;

/// The most bytes of output written as the termination message (ADR 0078).
const TERMINATION_MESSAGE_LIMIT: usize = 4 * 1024;

/// How long a failed call is made again, and how long the agent waits between two attempts.
#[derive(Clone, Copy, Debug)]
pub struct Retry {
    /// How long after the first attempt another may start.
    pub window: Duration,
    /// The wait between two attempts.
    pub pause: Duration,
}

impl Default for Retry {
    fn default() -> Self {
        Self {
            window: Duration::from_secs(30),
            pause: Duration::from_secs(1),
        }
    }
}

impl Retry {
    /// Makes `attempt` again while it fails with an error `transient` accepts and the window is
    /// open.
    async fn call<T, E, F>(
        self,
        transient: impl Fn(&E) -> bool,
        mut attempt: impl FnMut() -> F,
    ) -> Result<T, E>
    where
        F: Future<Output = Result<T, E>>,
    {
        let deadline = Instant::now() + self.window;
        loop {
            match attempt().await {
                Err(error) if transient(&error) && Instant::now() + self.pause < deadline => {
                    tokio::time::sleep(self.pause).await;
                }
                result => return result,
            }
        }
    }
}

/// Runs the job `settings` names. Returns the command's exit code, 128 and the signal's number
/// where a signal ended it, 125 where it did not run, and failure where the job could not be
/// described or its end not reported.
pub async fn run(settings: &RunJob) -> ExitCode {
    run_with(settings, Retry::default()).await
}

/// [`run`], with failed calls made again as `retry` says.
pub async fn run_with(settings: &RunJob, retry: Retry) -> ExitCode {
    match agent(settings, retry).await {
        Ok(code) => ExitCode::from(code),
        Err(reason) => {
            eprintln!("run-job: {reason}");
            ExitCode::FAILURE
        }
    }
}

/// The command's exit code, or why the agent has none to give.
async fn agent(settings: &RunJob, retry: Retry) -> Result<u8, String> {
    let Some(server) = &settings.server else {
        return from_file(settings, retry).await;
    };
    let job = settings.job.ok_or("CODEHUB_JOB is not set")?;
    let token = TokenSource::File(settings.token_file.clone())
        .token()
        .await
        .map_err(|error| format!("reading the job token failed: {error}"))?;
    let http = reqwest::Client::new();
    let api = JobApi::new(http.clone(), server, JobId::new(job), token, retry);
    let job = api
        .describe()
        .await
        .map_err(|error| format!("describing the job failed: {error}"))?;
    let result = execute(&job, http, retry).await;
    let code = exit_code(&result);
    api.report(&job, result)
        .await
        .map_err(|error| format!("reporting the job failed: {error}"))?;
    Ok(code)
}

/// Runs the job of the description file and writes the end of its output as the termination
/// message; there is no server to report to.
async fn from_file(settings: &RunJob, retry: Retry) -> Result<u8, String> {
    let path = &settings.description;
    let text = match tokio::fs::read(path).await {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err("CODEHUB_SERVER is not set".to_owned());
        }
        Err(error) => return Err(format!("reading {} failed: {error}", path.display())),
    };
    let job = description::parse(&text)
        .map_err(|error| format!("{} is not a job description: {error}", path.display()))?;
    let result = execute(&job, reqwest::Client::new(), retry).await;
    let output = match &result {
        Ok(execution) => execution.output.clone(),
        Err(error) => error.to_string(),
    };
    let log = &settings.termination_log;
    tokio::fs::write(log, tail(&output, TERMINATION_MESSAGE_LIMIT))
        .await
        .map_err(|error| format!("writing {} failed: {error}", log.display()))?;
    Ok(exit_code(&result))
}

/// Runs `job` as the host driver does. A fetch that failed is made again: the command has not
/// run, and the object cache keeps what was already fetched. The runner enforces the timeout, so
/// nothing here stops the job.
async fn execute(
    job: &Job,
    http: reqwest::Client,
    retry: Retry,
) -> Result<Execution, ExecutorError> {
    let executor = HostExecutor::new(std::env::temp_dir(), DEFAULT_OBJECT_CACHE_SIZE, http, None);
    retry
        .call(
            |error| matches!(error, ExecutorError::Download { .. }),
            || attempt(&executor, job),
        )
        .await
}

async fn attempt(executor: &HostExecutor, job: &Job) -> Result<Execution, ExecutorError> {
    // The sender stays alive so that nothing stops the job.
    let (_signal, stop) = Stop::channel();
    executor.run(job, stop).await
}

fn exit_code(result: &Result<Execution, ExecutorError>) -> u8 {
    match result.as_ref().map(|execution| execution.end) {
        // An exit status is a byte on this platform.
        Ok(End::Exited(code)) => u8::try_from(code).unwrap_or(1),
        Ok(End::Signalled(signal)) => 128_u8.saturating_add(signal),
        Ok(End::Stopped(_)) | Err(_) => NOT_STARTED_CODE,
    }
}

/// The last `limit` bytes of `text` at most, from a character's start.
fn tail(text: &str, limit: usize) -> &str {
    let mut start = text.len().saturating_sub(limit);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text.get(start..).unwrap_or_default()
}

#[cfg(test)]
mod tests;
