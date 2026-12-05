//! The `codehub-runner` binary's library and its composition site: claims the checks of a
//! codehub server and runs them on this machine.

pub mod check_executor;
pub mod config;
pub mod core;
pub mod executor;
pub mod host;
pub mod http_source;
pub mod job_source;
pub mod run_job;
mod telemetry;
pub mod token;
mod traceparent;

use std::fmt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

pub use crate::config::Config;
use crate::config::{CheckExecutor, Command, ExecutorKind};
use crate::core::Mode;
use crate::executor::Executor;
use crate::host::HostExecutor;
use crate::http_source::HttpJobSource;
use crate::job_source::{JobSource, SourceError};
use crate::telemetry::Telemetry;
use crate::token::{ClientCredentials, Secret, TokenSource};

/// Why the runner stopped.
#[derive(Debug)]
pub enum Error {
    /// The environment variable that should hold the client secret is not set.
    Secret(String),
    /// A claim failed in `--once` mode.
    Claim(SourceError),
    /// A setting the executor needs is not given.
    Missing(&'static str),
    /// The host executor could not clean its object cache.
    Cache(std::io::Error),
    /// The trace export could not be set up.
    Telemetry(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Secret(name) => write!(f, "the environment variable {name} is not set"),
            Self::Claim(error) => write!(f, "claiming a job failed: {error}"),
            Self::Missing(flag) => write!(f, "{flag} is required"),
            Self::Cache(error) => write!(f, "cleaning the object cache failed: {error}"),
            Self::Telemetry(reason) => write!(f, "setting up the trace export failed: {reason}"),
        }
    }
}

impl std::error::Error for Error {}

/// Runs the runner as `config` says.
///
/// This is the composition site: it builds the token source, the HTTP job source and the
/// executor `--executor` names, and hands them to the loop.
///
/// # Errors
///
/// An [`Error`] where a setting is missing or unusable, or where `--once` could not claim.
pub async fn run(config: Config) -> Result<ExitCode, Error> {
    match config.command {
        Some(Command::RunJob(settings)) => return Ok(run_job::run(&settings).await),
        Some(Command::CheckExecutor(check)) => return Ok(check_executor(*check).await),
        None => {}
    }
    let http = reqwest::Client::new();
    let mut hidden = None;
    let tokens = match (config.token_file, config.token_endpoint) {
        (Some(path), _) => TokenSource::File(path),
        (None, Some(endpoint)) => {
            // The command line requires both; an absent one cannot get here.
            let id = config.client_id.unwrap_or_default();
            let name = config.client_secret_env.unwrap_or_default();
            let secret = std::env::var(&name).map_err(|_| Error::Secret(name.clone()))?;
            hidden = Some(name);
            TokenSource::Credentials(ClientCredentials::new(
                http.clone(),
                endpoint,
                id,
                Secret::new(secret),
            ))
        }
        (None, None) => TokenSource::File(PathBuf::new()),
    };
    let server = config.server.ok_or(Error::Missing("--server"))?;
    let source: Arc<dyn JobSource> =
        Arc::new(HttpJobSource::new(http.clone(), &server, tokens).with_executor(config.executor));
    let mode = if config.once {
        Mode::Once
    } else {
        Mode::Forever
    };
    let executor: Arc<dyn Executor> = match config.executor {
        ExecutorKind::Host => {
            let work_dir = config.work_dir.unwrap_or_else(std::env::temp_dir);
            let host = HostExecutor::new(work_dir, config.object_cache_size, http, hidden);
            host.clean().await.map_err(Error::Cache)?;
            Arc::new(host)
        }
    };
    let telemetry = Telemetry::install().map_err(Error::Telemetry)?;
    let ran = core::run(&*source, &*executor, mode).await;
    if let Some(telemetry) = telemetry {
        telemetry.shutdown().await;
    }
    ran.map_err(Error::Claim)?;
    Ok(ExitCode::SUCCESS)
}

/// Runs the executor check: builds the executor `--executor` names as the runner does, with no
/// server and no token, runs one job through it, and prints how it ended.
async fn check_executor(check: CheckExecutor) -> ExitCode {
    let timeout = Duration::from_secs(check.timeout);
    let executor: Arc<dyn Executor> = match check.executor {
        ExecutorKind::Host => {
            let work_dir = check.work_dir.unwrap_or_else(std::env::temp_dir);
            Arc::new(HostExecutor::new(
                work_dir,
                check.object_cache_size,
                reqwest::Client::new(),
                None,
            ))
        }
    };
    check_executor::run(&*executor, &check.command, timeout)
        .await
        .finish()
}
