//! The `codehub-runner` binary's library and its composition site: claims the jobs of a codehub
//! server and starts each one's agent in an environment of a driver (ADR 0096).

pub mod check_executor;
pub mod config;
pub mod core;
pub mod driver;
pub mod host;
pub mod http_source;
pub mod job_source;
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
use crate::core::{Agent, Mode};
use crate::driver::Driver;
use crate::host::HostDriver;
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
    /// The trace export could not be set up.
    Telemetry(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Secret(name) => write!(f, "the environment variable {name} is not set"),
            Self::Claim(error) => write!(f, "claiming a job failed: {error}"),
            Self::Missing(flag) => write!(f, "{flag} is required"),
            Self::Telemetry(reason) => write!(f, "setting up the trace export failed: {reason}"),
        }
    }
}

impl std::error::Error for Error {}

/// Runs the runner as `config` says.
///
/// This is the composition site: it builds the token source, the HTTP job source and the driver
/// `--executor` names, and hands them to the loop with how to start the job agent.
///
/// # Errors
///
/// An [`Error`] where a setting is missing or unusable, or where `--once` could not claim.
pub async fn run(config: Config) -> Result<ExitCode, Error> {
    match config.command {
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
    let name = config.name.or_else(|| {
        let host = rustix::system::uname();
        let name = config::default_name(&host.nodename().to_string_lossy());
        if name.is_none() {
            eprintln!("the host name is not an instance name; claiming without one, see --name");
        }
        name
    });
    let mut source =
        HttpJobSource::new(http.clone(), &server, tokens).with_executor(config.executor);
    if let Some(name) = name {
        source = source.with_instance(name);
    }
    let source: Arc<dyn JobSource> = Arc::new(source);
    let mode = if config.once {
        Mode::Once
    } else {
        Mode::Forever
    };
    let driver: Arc<dyn Driver> = match config.executor {
        ExecutorKind::Host => {
            let work_dir = config.work_dir.unwrap_or_else(std::env::temp_dir);
            let host = HostDriver::new(work_dir);
            Arc::new(match hidden {
                Some(name) => host.hiding(name),
                None => host,
            })
        }
    };
    let agent = Agent {
        command: config.job_agent_command,
        server: config.job_server_url.unwrap_or(server),
        token_file: (!config.job_token_file.is_empty())
            .then(|| PathBuf::from(config.job_token_file)),
    };
    let telemetry = Telemetry::install().map_err(Error::Telemetry)?;
    let ran = core::run(&*source, &*driver, &agent, mode).await;
    if let Some(telemetry) = telemetry {
        telemetry.shutdown().await;
    }
    ran.map_err(Error::Claim)?;
    Ok(ExitCode::SUCCESS)
}

/// Runs the executor check: builds the driver `--executor` names as the runner does, with no
/// server and no token, runs one job's agent through it, and prints how it ended.
async fn check_executor(check: CheckExecutor) -> ExitCode {
    let timeout = Duration::from_secs(check.timeout);
    let driver: Arc<dyn Driver> = match check.executor {
        ExecutorKind::Host => Arc::new(HostDriver::new(
            check.work_dir.unwrap_or_else(std::env::temp_dir),
        )),
    };
    check_executor::run(&*driver, &check.job_agent_command, &check.command, timeout)
        .await
        .finish()
}
