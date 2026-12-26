//! The `codehub-runner` binary's library and its composition site: claims the jobs of a codehub
//! server and starts each one's agent in an environment of a driver (ADR 0096). The loop and its
//! ports are the crate `runner`'s, and each driver a crate of its own.

pub mod config;
pub mod http_source;
mod telemetry;
pub mod token;
mod traceparent;

use std::fmt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use driver_host::HostDriver;
use driver_kubernetes::KubernetesDriver;
use driver_kubernetes::api::ApiClient;
use driver_kubernetes::objects::{Placement, Resources, Template, VolumeLimits};
use runner::check_executor;
use runner::core::{Agent, Mode, Options};
use runner::driver::Driver;
use runner::job_source::{JobSource, SourceError};
use spiffe_tls::{Svid, SvidFiles};
use tokio::signal::unix::{SignalKind, signal};

pub use crate::config::Config;
use crate::config::{CheckExecutor, Command, ExecutorKind, Kubernetes};
use crate::http_source::HttpJobSource;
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
    /// The runner could not listen for SIGTERM.
    Signal(std::io::Error),
    /// The environments that dead runners left in the work directory could not be removed.
    Leftovers(std::io::Error),
    /// The kubernetes driver's settings are not usable.
    Kubernetes(String),
    /// The runner's X.509-SVID, its key or its bundle cannot be used, or the client presenting it
    /// cannot be built; carries a description.
    Svid(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Secret(name) => write!(f, "the environment variable {name} is not set"),
            Self::Claim(error) => write!(f, "claiming a job failed: {error}"),
            Self::Missing(flag) => write!(f, "{flag} is required"),
            Self::Telemetry(reason) => write!(f, "setting up the trace export failed: {reason}"),
            Self::Signal(error) => write!(f, "listening for SIGTERM failed: {error}"),
            Self::Leftovers(error) => write!(
                f,
                "removing the environments left in the work directory failed: {error}"
            ),
            Self::Kubernetes(reason) => write!(f, "the kubernetes executor: {reason}"),
            Self::Svid(reason) => write!(f, "the runner's SVID (--spiffe-*): {reason}"),
        }
    }
}

impl std::error::Error for Error {}

/// Runs the runner as `config` says.
///
/// This is the composition site: it builds the token source, the HTTP job source and the driver
/// `--executor` names, and hands them to the loop with how to start the job agent; the loop drains
/// on SIGTERM.
///
/// # Errors
///
/// An [`Error`] where a setting is missing or unusable, where SIGTERM cannot be listened for, or
/// where `--once` could not claim.
pub async fn run(config: Config) -> Result<ExitCode, Error> {
    match config.command {
        Some(Command::CheckExecutor(check)) => return Ok(check_executor(*check).await),
        None => {}
    }
    let mut hidden = None;
    let svid = match (
        config.spiffe_certificate,
        config.spiffe_key,
        config.spiffe_bundle,
        config.server_spiffe_id,
    ) {
        (Some(certificate), Some(key), Some(bundle), Some(server)) => {
            https_server(config.server.as_deref())?;
            let svid = Svid::load(SvidFiles {
                certificate,
                key,
                bundle,
            })
            .map_err(|error| Error::Svid(error.to_string()))?;
            Some((svid, server))
        }
        // The command line requires all four together.
        _ => None,
    };
    let http = match &svid {
        Some((svid, server)) => presenting(svid, server)?,
        None => reqwest::Client::new(),
    };
    // Dropped with `run`, which stops reading the SVID again.
    let _reloading = svid.as_ref().map(|(svid, _)| reloading(Arc::clone(svid)));
    let tokens = match (config.token_file, config.token_endpoint, &svid) {
        (_, _, Some(_)) => TokenSource::Svid,
        (Some(path), _, None) => TokenSource::File(path),
        (None, Some(endpoint), None) => {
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
        (None, None, None) => TokenSource::File(PathBuf::new()),
    };
    let server = config.server.ok_or(Error::Missing("--server"))?;
    let options = Options {
        mode: if config.once {
            Mode::Once
        } else {
            Mode::Forever
        },
        max_jobs: config.max_jobs,
        drain_timeout: Duration::from_secs(config.drain_timeout),
        start_timeout: Duration::from_secs(config.start_timeout),
    };
    let name = config.name.or_else(|| config::default_name(&host_name()));
    let driver: Arc<dyn Driver> = match config.executor {
        ExecutorKind::Host => {
            let work_dir = config.work_dir.unwrap_or_else(std::env::temp_dir);
            let host = HostDriver::new(work_dir).with_cache_size(config.object_cache_size);
            let removed = host.clear().await.map_err(Error::Leftovers)?;
            if removed > 0 {
                eprintln!("removed {removed} environments that dead runners left");
            }
            Arc::new(match hidden {
                Some(name) => host.hiding(name),
                None => host,
            })
        }
        ExecutorKind::Kubernetes => {
            if config.job_agent_image.is_none() {
                return Err(Error::Missing("--job-agent-image"));
            }
            Arc::new(kubernetes(&config.kubernetes).await?)
        }
    };
    let mut source = HttpJobSource::new(http, &server, tokens)
        .with_executor(config.executor, driver.isolation());
    if let Some(name) = &name {
        source = source.with_instance(name.clone());
    }
    let source: Arc<dyn JobSource> = Arc::new(source);
    let agent = Agent {
        image: config.job_agent_image,
        command: config.job_agent_command,
        server: config.job_server_url.unwrap_or(server),
        token_file: job_token_file(config.executor, &config.job_token_file)?,
    };
    let telemetry = Telemetry::install().map_err(Error::Telemetry)?;
    let mut terminate = signal(SignalKind::terminate()).map_err(Error::Signal)?;
    match name {
        Some(name) => eprintln!("runner {name} takes up to {} jobs", options.max_jobs),
        None => eprintln!(
            "a runner without an instance name takes up to {} jobs: the host name does not have \
             the form of one, see --name",
            options.max_jobs
        ),
    }
    let ran = runner::core::run(source, driver, &agent, options, async move {
        terminate.recv().await;
    })
    .await;
    if let Some(telemetry) = telemetry {
        telemetry.shutdown().await;
    }
    ran.map_err(Error::Claim)?;
    Ok(ExitCode::SUCCESS)
}

/// How often the runner's SVID is read again from its files.
const SVID_RELOAD_INTERVAL: Duration = Duration::from_secs(10);

/// An HTTP client presenting `svid` and taking only the server whose SVID names `server`.
fn presenting(svid: &Arc<Svid>, server: &str) -> Result<reqwest::Client, Error> {
    let tls =
        spiffe_tls::client_config(svid, server).map_err(|error| Error::Svid(error.to_string()))?;
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        // A redirect to plain HTTP would send the call with no SVID and no check of the server.
        .https_only(true)
        .build()
        .map_err(|error| Error::Svid(error.to_string()))
}

/// Refuses `server` unless it is an `https://` URL: a runner presenting an SVID calls the mTLS
/// listener, and over plain HTTP it would present no SVID and check no server's.
fn https_server(server: Option<&str>) -> Result<(), Error> {
    let https = server
        .and_then(|server| reqwest::Url::parse(server).ok())
        .is_some_and(|url| url.scheme() == "https");
    if https {
        Ok(())
    } else {
        Err(Error::Svid(
            "--server must be an https:// URL where the runner presents an SVID".to_owned(),
        ))
    }
}

/// Reads `svid`'s files again every [`SVID_RELOAD_INTERVAL`] until dropped. Where they cannot be
/// used, the SVID read before stays in use and the failure is printed.
fn reloading(svid: Arc<Svid>) -> Aborting {
    Aborting(tokio::spawn(async move {
        let mut ticks = tokio::time::interval(SVID_RELOAD_INTERVAL);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            if let Err(error) = svid.reload() {
                eprintln!("the SVID's files cannot be used, keeping the SVID in use: {error}");
            }
        }
    }))
}

/// A task that is aborted when this is dropped.
struct Aborting(tokio::task::JoinHandle<()>);

impl Drop for Aborting {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Where a job's environment holds its job token: `file`, or none where it is empty, which puts
/// the token in a variable instead. The kubernetes executor refuses an empty one, since a
/// variable is written into the Pod's spec, which whoever reads the Sandbox or the Pod reads.
fn job_token_file(executor: ExecutorKind, file: &str) -> Result<Option<PathBuf>, Error> {
    if !file.is_empty() {
        return Ok(Some(PathBuf::from(file)));
    }
    match executor {
        ExecutorKind::Host => Ok(None),
        ExecutorKind::Kubernetes => Err(Error::Kubernetes(
            "an empty --job-token-file would put the job token in the Pod's spec; give a path"
                .to_owned(),
        )),
    }
}

/// The machine's host name, the default name of a runner instance.
fn host_name() -> String {
    rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned()
}

/// The kubernetes driver `settings` configure: the API server named, or the cluster's own as its
/// Pod sees it, with the token and the authorities in their files.
async fn kubernetes(settings: &Kubernetes) -> Result<KubernetesDriver, Error> {
    let namespace = settings
        .kubernetes_namespace
        .clone()
        .ok_or(Error::Missing("--kubernetes-namespace"))?;
    let pool = settings
        .kubernetes_pool
        .clone()
        .ok_or(Error::Missing("--kubernetes-pool"))?;
    let server = match &settings.kubernetes_api_server {
        Some(server) => server.clone(),
        None => in_cluster(
            std::env::var("KUBERNETES_SERVICE_HOST").ok(),
            std::env::var("KUBERNETES_SERVICE_PORT").ok(),
        )
        .ok_or(Error::Missing("--kubernetes-api-server"))?,
    };
    let ca = tokio::fs::read(&settings.kubernetes_ca_file)
        .await
        .map_err(|error| {
            Error::Kubernetes(format!(
                "reading {} failed: {error}",
                settings.kubernetes_ca_file.display()
            ))
        })?;
    let api = ApiClient::new(&server, settings.kubernetes_token_file.clone(), Some(&ca))
        .map_err(Error::Kubernetes)?;
    KubernetesDriver::new(
        api,
        Template {
            namespace,
            pool,
            runtime_class: settings.kubernetes_runtime_class.clone(),
            user: settings.kubernetes_user,
            resources: Resources {
                cpu: settings.kubernetes_cpu.clone(),
                memory: settings.kubernetes_memory.clone(),
                ephemeral_storage: settings.kubernetes_ephemeral_storage.clone(),
            },
            volumes: VolumeLimits {
                work: settings.kubernetes_work_size_limit.clone(),
                cache: settings.kubernetes_cache_size_limit.clone(),
            },
            placement: Placement {
                node_selector: settings
                    .kubernetes_node_selector
                    .clone()
                    .unwrap_or_default(),
                tolerations: settings.kubernetes_tolerations.clone().unwrap_or_default(),
                priority_class_name: settings.kubernetes_priority_class_name.clone(),
            },
        },
    )
    .map_err(Error::Kubernetes)
}

/// The API server's URL inside a cluster, from the host and port Kubernetes gives every Pod.
fn in_cluster(host: Option<String>, port: Option<String>) -> Option<String> {
    let (host, port) = (host?, port?);
    if host.contains(':') {
        Some(format!("https://[{host}]:{port}"))
    } else {
        Some(format!("https://{host}:{port}"))
    }
}

/// Runs the executor check: builds the driver `--executor` names as the runner does, with no
/// server and no token, runs one job's agent through it, and prints how it ended.
async fn check_executor(check: CheckExecutor) -> ExitCode {
    let timeout = Duration::from_secs(check.timeout);
    let driver: Arc<dyn Driver> = match check.executor {
        ExecutorKind::Host => Arc::new(HostDriver::new(
            check.work_dir.unwrap_or_else(std::env::temp_dir),
        )),
        ExecutorKind::Kubernetes => match kubernetes(&check.kubernetes).await {
            Ok(driver) => Arc::new(driver),
            Err(error) => {
                return check_executor::Outcome {
                    stdout: String::new(),
                    stderr: format!("check-executor: {error}\n"),
                    code: 125,
                }
                .finish();
            }
        },
    };
    check_executor::run(
        &*driver,
        &check.job_agent_command,
        check.job_agent_image.as_deref(),
        &check.command,
        timeout,
    )
    .await
    .finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_api_server_inside_a_cluster_is_its_service_address_with_ipv6_in_brackets() {
        let url = |host: &str| in_cluster(Some(host.to_owned()), Some("443".to_owned()));
        assert_eq!(url("10.0.0.1").as_deref(), Some("https://10.0.0.1:443"));
        assert_eq!(url("fd00::1").as_deref(), Some("https://[fd00::1]:443"));
        assert_eq!(in_cluster(None, Some("443".to_owned())), None);
    }

    #[test]
    fn a_runner_presenting_an_svid_takes_only_an_https_server() {
        for server in [
            Some("http://runner-api:8443"),
            Some("HTTP://runner-api:8443"),
            Some("runner-api:8443"),
            Some(""),
            None,
        ] {
            assert!(
                matches!(https_server(server), Err(Error::Svid(_))),
                "{server:?}"
            );
        }
        // The control: the mTLS listener's URL, whatever the case of its scheme.
        for server in ["https://runner-api:8443", "HTTPS://runner-api:8443"] {
            assert!(https_server(Some(server)).is_ok(), "{server}");
        }
    }

    #[test]
    fn an_empty_job_token_file_puts_the_token_in_a_variable_on_host_and_is_refused_on_kubernetes() {
        assert_eq!(
            job_token_file(ExecutorKind::Host, "").unwrap(),
            None,
            "a variable"
        );
        let refused = job_token_file(ExecutorKind::Kubernetes, "").unwrap_err();
        assert!(refused.to_string().contains("Pod's spec"), "{refused}");
        assert_eq!(
            job_token_file(ExecutorKind::Kubernetes, "/run/codehub/job-token").unwrap(),
            Some(PathBuf::from("/run/codehub/job-token"))
        );
    }
}
