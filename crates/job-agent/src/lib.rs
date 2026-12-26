//! The job agent (ADR 0096, issue #447 items 17 to 19): what every driver starts in a job's
//! environment under `executor/v2`. It describes one job through the job API, runs its command,
//! uploads what the object store lacks, reports the end, and never contacts the runner. It shares
//! only `api-spec`'s `job` module with codehub.

mod api;
mod description;
pub mod executor;
pub mod identity;
pub mod job;
pub mod local;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use tokio::signal::unix::{SignalKind, signal};
use tokio::time::Instant;

use crate::api::JobApi;
use crate::executor::{End, Execution, ExecutorError, Stop};
use crate::identity::{IdentityFile, IdentityToken};
use crate::job::{Job, JobId, StopReason};
use crate::local::LocalExecutor;

/// The most bytes the object cache keeps between jobs.
pub const OBJECT_CACHE_SIZE: u64 = 10 * 1024 * 1024 * 1024;

/// The exit code where the command did not run, which no end of the command gives.
const NOT_STARTED_CODE: u8 = 125;

/// The exit code where the environment was stopped: 128 and the number of `SIGTERM`.
const STOPPED_CODE: u8 = 143;

/// The exit code where the job's secrets could not be fetched before its command (ADR 0111), as
/// where OpenBao stalls: the agent reports nothing, and the runner gives the job back to the queue
/// rather than report a failure, which would revert a sound change (`runner.md`).
const GIVE_BACK_CODE: u8 = 75;

/// What the environment gives the agent, read from its variables.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    /// `CODEHUB_SERVER`: the server's base URL. Where absent or empty, no server is called.
    pub server: Option<String>,
    /// `CODEHUB_JOB`: the job's number; with no server, the path of the job's description.
    pub job: Option<String>,
    /// `CODEHUB_JOB_TOKEN_FILE`: the file holding the job token.
    pub token_file: Option<PathBuf>,
    /// `CODEHUB_JOB_TOKEN`: the job token, where no file holds it.
    pub token: Option<String>,
    /// `CODEHUB_CACHE_DIR`: where the object cache is kept.
    pub cache_dir: Option<PathBuf>,
    /// `CODEHUB_CACHE_MAX_BYTES`: the most bytes the object cache keeps between jobs;
    /// [`OBJECT_CACHE_SIZE`] where absent or not a number.
    pub cache_size: Option<u64>,
    /// Where the job's directory is made: the agent's working directory.
    pub work_dir: PathBuf,
}

impl Settings {
    /// The settings `variable` gives, each read by its name, with the job's directory under
    /// `work_dir`.
    #[must_use]
    pub fn from(variable: impl Fn(&str) -> Option<OsString>, work_dir: PathBuf) -> Self {
        let path = |name: &str| {
            variable(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let text = |name: &str| {
            variable(name)
                .filter(|value| !value.is_empty())
                .map(|value| value.to_string_lossy().into_owned())
        };
        Self {
            server: text("CODEHUB_SERVER"),
            job: text("CODEHUB_JOB"),
            token_file: path("CODEHUB_JOB_TOKEN_FILE"),
            token: text("CODEHUB_JOB_TOKEN"),
            cache_dir: path("CODEHUB_CACHE_DIR"),
            cache_size: text("CODEHUB_CACHE_MAX_BYTES").and_then(|size| size.parse().ok()),
            work_dir,
        }
    }

    /// The settings of this process's environment, with its working directory.
    #[must_use]
    pub fn from_env() -> Self {
        let work_dir = std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir());
        Self::from(|name| std::env::var_os(name), work_dir)
    }
}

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

    /// Makes `attempt` again, after the pause, while it fails with an error `transient` accepts,
    /// up to `tries` attempts in all however long each took.
    async fn tries<T, E, F>(
        self,
        tries: u32,
        transient: impl Fn(&E) -> bool,
        mut attempt: impl FnMut() -> F,
    ) -> Result<T, E>
    where
        F: Future<Output = Result<T, E>>,
    {
        let mut made = 1;
        loop {
            match attempt().await {
                Err(error) if transient(&error) && made < tries => {
                    tokio::time::sleep(self.pause).await;
                    made += 1;
                }
                result => return result,
            }
        }
    }
}

/// Runs the job `settings` names, and stops it where the agent is sent `SIGTERM`. Returns the
/// command's exit code, 128 and the signal's number where a signal ended it, 125 where it did not
/// run, 143 where the environment was stopped, 75 where its secrets or a check's identity token
/// could not be fetched, which the runner takes as the job given back, and failure where the job could not be described or
/// its end not reported.
pub async fn run(settings: &Settings) -> ExitCode {
    let (sender, stop) = Stop::channel();
    let mut terminate = match signal(SignalKind::terminate()) {
        Ok(terminate) => terminate,
        Err(error) => {
            eprintln!("job-agent: cannot watch for SIGTERM: {error}");
            return ExitCode::FAILURE;
        }
    };
    let job = run_with(settings, Retry::default(), stop);
    tokio::pin!(job);
    tokio::select! {
        code = &mut job => code,
        _ = terminate.recv() => {
            // The job ends its command and returns, so the stop is awaited, not dropped.
            sender.send(StopReason::Stopped);
            job.await
        }
    }
}

/// [`run`], with failed calls made again as `retry` says and the job stopped where `stop` asks.
pub async fn run_with(settings: &Settings, retry: Retry, stop: Stop) -> ExitCode {
    match agent(settings, retry, stop).await {
        Ok(code) => ExitCode::from(code),
        Err(reason) => {
            eprintln!("job-agent: {reason}");
            ExitCode::FAILURE
        }
    }
}

/// The command's exit code, or why the agent has none to give.
async fn agent(settings: &Settings, retry: Retry, stop: Stop) -> Result<u8, String> {
    let Some(server) = &settings.server else {
        return from_file(settings, retry, stop).await;
    };
    let job = settings.job.as_deref().ok_or("CODEHUB_JOB is not set")?;
    let job = job
        .parse()
        .map_err(|_| format!("CODEHUB_JOB is not a job's number: {job}"))?;
    let token = token(settings).await?;
    let http = reqwest::Client::new();
    let api = JobApi::new(http.clone(), server, JobId::new(job), token, retry);
    let mut job = api
        .describe()
        .await
        .map_err(|error| format!("describing the job failed: {error}"))?;
    // A check's job runs against a landed changeset and is trusted; a run's job is given none.
    // Secrets the job API could not hand over within the retry window say nothing of the change,
    // so the job is given back, not failed.
    if job.run.is_none() {
        match api.secrets().await {
            Ok(secrets) => job.secrets = secrets,
            Err(error) => {
                eprintln!(
                    "job-agent: fetching the job's secrets failed: {error}; giving the job back"
                );
                return Ok(GIVE_BACK_CODE);
            }
        }
    }
    let result = if job.run.is_none() {
        match identity::fetch(&api).await {
            Ok(Some(token)) => {
                with_identity(settings, job.clone(), &api, token, http, retry, stop).await
            }
            Ok(None) => execute(settings, &job, http, retry, stop).await,
            Err(error) => {
                eprintln!(
                    "job-agent: fetching the job's identity token failed: {error}; giving the job back"
                );
                return Ok(GIVE_BACK_CODE);
            }
        }
    } else {
        execute(settings, &job, http, retry, stop).await
    };
    if let Ok(Execution {
        objects: Some(counts),
        ..
    }) = &result
    {
        eprintln!(
            "job {}: {} objects downloaded, {} taken from the object cache",
            job.id, counts.downloaded, counts.cached
        );
    }
    // A stopped environment's job has ended on the server, which takes no report of it.
    if stopped(&result) {
        return Ok(STOPPED_CODE);
    }
    let code = exit_code(&result);
    api.report(&job, result)
        .await
        .map_err(|error| format!("reporting the job failed: {error}"))?;
    Ok(code)
}

/// Runs `job` with `token` in a file outside the job's directory, named to the command by
/// `CODEHUB_ID_TOKEN_FILE` and written again before it expires until the command ends, then
/// removed. A file that could not be written leaves the command unstarted.
async fn with_identity(
    settings: &Settings,
    mut job: Job,
    api: &JobApi,
    token: IdentityToken,
    http: reqwest::Client,
    retry: Retry,
    stop: Stop,
) -> Result<Execution, ExecutorError> {
    let file = IdentityFile::new(settings.work_dir.join(format!(
        "codehub-identity-token-{}-{}",
        std::process::id(),
        job.id
    )));
    let written = match tokio::fs::create_dir_all(&settings.work_dir).await {
        Ok(()) => file.write(&token).await,
        Err(error) => Err(error),
    };
    let result = match written {
        Ok(()) => {
            job.identity = Some(file.clone());
            let renewed = identity::renew(api, &file, token.lifetime(), retry.pause);
            tokio::select! {
                result = execute(settings, &job, http, retry, stop) => result,
                never = renewed => match never {},
            }
        }
        Err(error) => Err(ExecutorError::Directory(error)),
    };
    if let Err(error) = file.remove().await {
        eprintln!(
            "job {}: removing the identity token's file failed: {error}",
            job.id
        );
    }
    result
}

/// The job token, from its file where one is named and otherwise from its variable.
async fn token(settings: &Settings) -> Result<String, String> {
    let token = match (&settings.token_file, &settings.token) {
        (Some(path), _) => tokio::fs::read_to_string(path).await.map_err(|error| {
            format!(
                "reading the job token from {} failed: {error}",
                path.display()
            )
        })?,
        (None, Some(token)) => token.clone(),
        (None, None) => {
            return Err(
                "neither CODEHUB_JOB_TOKEN_FILE nor CODEHUB_JOB_TOKEN gives the job token"
                    .to_owned(),
            );
        }
    };
    let token = token.trim();
    if token.is_empty() {
        return Err("the job token is empty".to_owned());
    }
    Ok(token.to_owned())
}

/// Runs the job of the description file `CODEHUB_JOB` names and prints the end of its output on
/// standard output; there is no server to report to.
async fn from_file(settings: &Settings, retry: Retry, stop: Stop) -> Result<u8, String> {
    let path = settings
        .job
        .as_deref()
        .ok_or("neither CODEHUB_SERVER nor CODEHUB_JOB is set")?;
    let text = tokio::fs::read(path)
        .await
        .map_err(|error| format!("reading {path} failed: {error}"))?;
    let job = description::parse(&text)
        .map_err(|error| format!("{path} is not a job description: {error}"))?;
    let result = execute(settings, &job, reqwest::Client::new(), retry, stop).await;
    match &result {
        Ok(execution) => print!("{}", execution.output),
        Err(error) => println!("{error}"),
    }
    if stopped(&result) {
        return Ok(STOPPED_CODE);
    }
    Ok(exit_code(&result))
}

/// Runs `job` in a directory under the working directory. A fetch that failed is made again:
/// the command has not run, and the object cache keeps what was already fetched. The runner
/// enforces the timeout by stopping the environment.
async fn execute(
    settings: &Settings,
    job: &Job,
    http: reqwest::Client,
    retry: Retry,
    stop: Stop,
) -> Result<Execution, ExecutorError> {
    let cache_dir = settings
        .cache_dir
        .clone()
        .unwrap_or_else(|| settings.work_dir.join("objects"));
    let executor = LocalExecutor::new(
        settings.work_dir.clone(),
        cache_dir,
        settings.cache_size.unwrap_or(OBJECT_CACHE_SIZE),
        http,
    );
    retry
        .call(
            |error| matches!(error, ExecutorError::Download { .. }),
            || executor.run(job, stop.clone()),
        )
        .await
}

fn stopped(result: &Result<Execution, ExecutorError>) -> bool {
    matches!(
        result,
        Ok(Execution {
            end: End::Stopped(_),
            ..
        })
    )
}

fn exit_code(result: &Result<Execution, ExecutorError>) -> u8 {
    match result.as_ref().map(|execution| execution.end) {
        // An exit status is a byte on this platform.
        Ok(End::Exited(code)) => u8::try_from(code).unwrap_or(1),
        Ok(End::Signalled(signal)) => 128_u8.saturating_add(signal),
        Ok(End::Stopped(_)) | Err(_) => NOT_STARTED_CODE,
    }
}

#[cfg(test)]
mod tests;
