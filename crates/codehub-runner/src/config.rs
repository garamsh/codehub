//! The runner's settings, read from flags and the environment.

use std::fmt;
use std::num::NonZeroUsize;
use std::path::PathBuf;

use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};
use driver_kubernetes::objects::{Affinity, NodeSelector, Tolerations};

/// Where a job's environment holds its job token, where no other place is given.
pub const DEFAULT_JOB_TOKEN_FILE: &str = "/run/codehub/job-token";

/// The job agent's program, where no other is given: `job-agent` on the `PATH`.
pub const DEFAULT_JOB_AGENT_COMMAND: &str = "job-agent";

/// The default of `--drain-timeout`, 10 minutes.
pub const DEFAULT_DRAIN_TIMEOUT_SECONDS: u64 = 10 * 60;

/// The default of `--start-timeout`, 10 minutes.
pub const DEFAULT_START_TIMEOUT_SECONDS: u64 = 10 * 60;

/// The user a kubernetes job runs as where no other is given: the job agent image's user.
pub const DEFAULT_KUBERNETES_USER: u32 = 10001;

/// The CPU a kubernetes job asks for and is limited to where no other is given.
pub const DEFAULT_KUBERNETES_CPU: &str = "1";

/// The memory a kubernetes job asks for and is limited to where no other is given.
pub const DEFAULT_KUBERNETES_MEMORY: &str = "2Gi";

/// The ephemeral storage a kubernetes job asks for and is limited to where no other is given.
pub const DEFAULT_KUBERNETES_EPHEMERAL_STORAGE: &str = "10Gi";

/// Where a Pod holds its service account's token, which the kubernetes driver calls the API
/// server with where no other file is given.
pub const DEFAULT_KUBERNETES_TOKEN_FILE: &str =
    "/var/run/secrets/kubernetes.io/serviceaccount/token";

/// Where a Pod holds the certificate of its cluster's authority.
pub const DEFAULT_KUBERNETES_CA_FILE: &str = "/var/run/secrets/kubernetes.io/serviceaccount/ca.crt";

/// The most bytes the host driver's shared object cache keeps between jobs by default: 10 GiB.
pub const DEFAULT_OBJECT_CACHE_SIZE: u64 = 10 * 1024 * 1024 * 1024;

/// Where the runner runs a job's command.
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum ExecutorKind {
    /// As a process of this machine.
    Host,
    /// As an agent-sandbox `Sandbox` in a Kubernetes namespace (ADR 0096).
    Kubernetes,
}

/// The kubernetes driver's settings, for `--executor kubernetes`.
#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct Kubernetes {
    /// The namespace of the pool's jobs, in which the runner makes each job's Sandbox and Secret.
    #[arg(long, env = "CODEHUB_RUNNER_KUBERNETES_NAMESPACE")]
    pub kubernetes_namespace: Option<String>,

    /// The pool's name as a label value, which marks what the runner makes so that the pool's
    /// runners sweep it, and no other pool's.
    #[arg(long, env = "CODEHUB_RUNNER_KUBERNETES_POOL")]
    pub kubernetes_pool: Option<String>,

    /// The RuntimeClass each job's Pod runs under; the cluster's default where absent.
    #[arg(long, env = "CODEHUB_RUNNER_KUBERNETES_RUNTIME_CLASS")]
    pub kubernetes_runtime_class: Option<String>,

    /// The user and group a job's program runs as, and which owns its files; not root.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_KUBERNETES_USER",
        default_value_t = DEFAULT_KUBERNETES_USER,
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    pub kubernetes_user: u32,

    /// The CPU each job's Pod asks for and is limited to, as a Kubernetes quantity.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_KUBERNETES_CPU",
        default_value = DEFAULT_KUBERNETES_CPU
    )]
    pub kubernetes_cpu: String,

    /// The memory each job's Pod asks for and is limited to, as a Kubernetes quantity.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_KUBERNETES_MEMORY",
        default_value = DEFAULT_KUBERNETES_MEMORY
    )]
    pub kubernetes_memory: String,

    /// The ephemeral storage each job's Pod asks for and is limited to, its working directory and
    /// object cache included, as a Kubernetes quantity.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_KUBERNETES_EPHEMERAL_STORAGE",
        default_value = DEFAULT_KUBERNETES_EPHEMERAL_STORAGE
    )]
    pub kubernetes_ephemeral_storage: String,

    /// The most each job's working directory holds, as a Kubernetes quantity; past it the kubelet
    /// evicts the job's Pod. Only the ephemeral storage bounds it where absent.
    #[arg(long, env = "CODEHUB_RUNNER_KUBERNETES_WORK_SIZE_LIMIT")]
    pub kubernetes_work_size_limit: Option<String>,

    /// The most each job's object cache holds, as a Kubernetes quantity; past it the kubelet
    /// evicts the job's Pod. Only the ephemeral storage bounds it where absent.
    #[arg(long, env = "CODEHUB_RUNNER_KUBERNETES_CACHE_SIZE_LIMIT")]
    pub kubernetes_cache_size_limit: Option<String>,

    /// The labels of the nodes each job's Pod may run on, as a JSON object of label names to
    /// values; any node where absent.
    #[arg(long, env = "CODEHUB_RUNNER_KUBERNETES_NODE_SELECTOR")]
    pub kubernetes_node_selector: Option<NodeSelector>,

    /// The taints each job's Pod tolerates, as a JSON array of Kubernetes tolerations; none where
    /// absent.
    #[arg(long, env = "CODEHUB_RUNNER_KUBERNETES_TOLERATIONS")]
    pub kubernetes_tolerations: Option<Tolerations>,

    /// The PriorityClass each job's Pod is scheduled and preempted by; the cluster's default where
    /// absent.
    #[arg(long, env = "CODEHUB_RUNNER_KUBERNETES_PRIORITY_CLASS_NAME")]
    pub kubernetes_priority_class_name: Option<String>,

    /// The nodes each job's Pod is drawn to and the Pods it is placed near or kept apart from, as
    /// a JSON object of a Kubernetes `affinity` (`nodeAffinity`, `podAffinity`,
    /// `podAntiAffinity`); none where absent.
    #[arg(long, env = "CODEHUB_RUNNER_KUBERNETES_AFFINITY")]
    pub kubernetes_affinity: Option<Affinity>,

    /// The API server's base URL; where absent, the one `KUBERNETES_SERVICE_HOST` and
    /// `KUBERNETES_SERVICE_PORT` give inside a cluster.
    #[arg(long, env = "CODEHUB_RUNNER_KUBERNETES_API_SERVER")]
    pub kubernetes_api_server: Option<String>,

    /// A file holding the bearer token for the API server, read again before each call.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_KUBERNETES_TOKEN_FILE",
        default_value = DEFAULT_KUBERNETES_TOKEN_FILE
    )]
    pub kubernetes_token_file: PathBuf,

    /// The PEM bundle of the authorities the API server's certificate is checked against.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_KUBERNETES_CA_FILE",
        default_value = DEFAULT_KUBERNETES_CA_FILE
    )]
    pub kubernetes_ca_file: PathBuf,
}

/// What the runner does instead of claiming jobs.
#[derive(Subcommand, Debug)]
pub enum Command {
    /// Runs one job with no files and a given command through the configured executor, with no
    /// server, and exits with the command's code.
    CheckExecutor(Box<CheckExecutor>),
}

/// The settings of `check-executor`: the executor's, as the runner takes them, and the job's.
#[derive(Args, Debug)]
pub struct CheckExecutor {
    /// The command to run under `/bin/sh -c`.
    #[arg(long)]
    pub command: String,

    /// Seconds after which the job is stopped as timed out.
    #[arg(
        long,
        default_value_t = runner::check_executor::DEFAULT_TIMEOUT_SECONDS,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    pub timeout: u64,

    /// Where the job's directories are made, for the host executor; the system's temporary
    /// directory where absent.
    #[arg(long, env = "CODEHUB_RUNNER_WORK_DIR")]
    pub work_dir: Option<PathBuf>,

    /// The job agent's program, which the driver starts in each job's environment.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_JOB_AGENT_COMMAND",
        default_value = DEFAULT_JOB_AGENT_COMMAND
    )]
    pub job_agent_command: String,

    /// The image holding the job agent, which the kubernetes driver makes each job's Pod from.
    #[arg(long, env = "CODEHUB_RUNNER_JOB_AGENT_IMAGE")]
    pub job_agent_image: Option<String>,

    /// Where the job's command runs.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_EXECUTOR",
        value_enum,
        default_value = "host"
    )]
    pub executor: ExecutorKind,

    /// The kubernetes driver's settings.
    #[command(flatten)]
    pub kubernetes: Kubernetes,
}

/// A setting the runner no longer takes. Given, it is refused by name at start rather than passed
/// over, since a runner that still names one meant something by it.
struct Removed {
    flag: &'static str,
    variable: &'static str,
    /// What else to remove with it, after "remove it"; empty where nothing.
    also: &'static str,
}

/// The settings of the client-credentials grant, which the runner no longer takes: it keeps no
/// shared secret, and names itself by `--token-file` or its X.509-SVID alone (ADR 0124).
const REMOVED: [Removed; 3] = [
    Removed {
        flag: "--token-endpoint",
        variable: "CODEHUB_RUNNER_TOKEN_ENDPOINT",
        also: "",
    },
    Removed {
        flag: "--client-id",
        variable: "CODEHUB_RUNNER_CLIENT_ID",
        also: "",
    },
    Removed {
        flag: "--client-secret-env",
        variable: "CODEHUB_RUNNER_CLIENT_SECRET_ENV",
        // The runner kept the variable it named from a host job's environment; with the setting
        // gone, a secret left in it would reach the jobs.
        also: ", and the variable it named from the runner's environment, which the host \
               driver's jobs would otherwise be given",
    },
];

/// The message refusing the first setting of [`REMOVED`] that `args` gives as an option or the
/// environment as a variable `is_set` says is set; none where neither gives one.
fn removed_setting(args: &[String], is_set: impl Fn(&str) -> bool) -> Option<String> {
    // What follows `--` is a command's words, not the runner's options.
    let options = args.split(|arg| arg == "--").next().unwrap_or_default();
    REMOVED.iter().find_map(|removed| {
        let named = options.iter().any(|arg| {
            arg == removed.flag
                || arg
                    .strip_prefix(removed.flag)
                    .is_some_and(|rest| rest.starts_with('='))
        });
        (named || is_set(removed.variable)).then(|| {
            format!(
                "{} ({}) is no longer a setting: the runner keeps no client secret and names \
                 itself by --token-file or its X.509-SVID (--spiffe-certificate); remove it{}",
                removed.flag, removed.variable, removed.also
            )
        })
    })
}

/// The runner's settings.
#[derive(Parser)]
#[command(
    name = "codehub-runner",
    about = "Runs the checks of a codehub server on this machine",
    subcommand_negates_reqs = true,
    group = ArgGroup::new("credentials")
        .required(true)
        .args(["token_file", "spiffe_certificate"]),
)]
pub struct Config {
    /// A mode other than claiming jobs.
    #[command(subcommand)]
    pub command: Option<Command>,

    /// The server's base URL.
    #[arg(long, env = "CODEHUB_RUNNER_SERVER", required = true)]
    pub server: Option<String>,

    /// A file holding the bearer token, read again before each request.
    #[arg(long, env = "CODEHUB_RUNNER_TOKEN_FILE")]
    pub token_file: Option<PathBuf>,

    /// A file holding this runner's X.509-SVID, PEM, leaf first, presented to the server's SPIFFE
    /// mTLS listener in place of a bearer token (ADR 0093); read again when it changes. The
    /// server's URL is then the mTLS listener's, `https://`, which answers no job agent, so
    /// `--job-server-url` names the server's HTTP listener.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_SPIFFE_CERTIFICATE",
        requires_all = ["spiffe_key", "spiffe_bundle", "server_spiffe_id", "job_server_url"]
    )]
    pub spiffe_certificate: Option<PathBuf>,

    /// The file holding the X.509-SVID's private key, PEM; read again with the certificate.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_SPIFFE_KEY",
        requires = "spiffe_certificate"
    )]
    pub spiffe_key: Option<PathBuf>,

    /// The file holding the trust domain's CA certificates, PEM, which the server's SVID chains
    /// to; read again with the certificate.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_SPIFFE_BUNDLE",
        requires = "spiffe_certificate"
    )]
    pub spiffe_bundle: Option<PathBuf>,

    /// The SPIFFE ID the server's X.509-SVID must name, whole, as
    /// `spiffe://example.org/codehub/runner-api`; any other server is refused.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_SERVER_SPIFFE_ID",
        requires = "spiffe_certificate"
    )]
    pub server_spiffe_id: Option<String>,

    /// Where jobs' directories are made; the system's temporary directory where absent.
    #[arg(long, env = "CODEHUB_RUNNER_WORK_DIR")]
    pub work_dir: Option<PathBuf>,

    /// The job agent's program, which the driver starts in each job's environment.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_JOB_AGENT_COMMAND",
        default_value = DEFAULT_JOB_AGENT_COMMAND
    )]
    pub job_agent_command: String,

    /// The image holding the job agent, which the kubernetes driver makes each job's Pod from.
    #[arg(long, env = "CODEHUB_RUNNER_JOB_AGENT_IMAGE")]
    pub job_agent_image: Option<String>,

    /// The server's base URL as a job's environment reaches it; `--server` where absent.
    #[arg(long, env = "CODEHUB_RUNNER_JOB_SERVER_URL")]
    pub job_server_url: Option<String>,

    /// Where a job's environment holds its job token; empty, the token goes in the variable
    /// `CODEHUB_JOB_TOKEN` instead, which the kubernetes executor refuses.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_JOB_TOKEN_FILE",
        default_value = DEFAULT_JOB_TOKEN_FILE
    )]
    pub job_token_file: String,

    /// Claim once, run the job it returns, and exit.
    #[arg(long)]
    pub once: bool,

    /// The most jobs run at once.
    #[arg(long, env = "CODEHUB_RUNNER_MAX_JOBS", default_value_t = NonZeroUsize::MIN)]
    pub max_jobs: NonZeroUsize,

    /// This runner process's instance name, unique among the instances of its pool; the host
    /// name where absent, and none where the host name does not have the form of one.
    #[arg(long, env = "CODEHUB_RUNNER_NAME", value_parser = instance_name)]
    pub name: Option<String>,

    /// Seconds running jobs have to end after SIGTERM, before they are stopped and released.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_DRAIN_TIMEOUT",
        default_value_t = DEFAULT_DRAIN_TIMEOUT_SECONDS
    )]
    pub drain_timeout: u64,

    /// Seconds a job's environment has to start, after which it is removed and its job released
    /// to the queue.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_START_TIMEOUT",
        default_value_t = DEFAULT_START_TIMEOUT_SECONDS,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    pub start_timeout: u64,

    /// Where a job's command runs.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_EXECUTOR",
        value_enum,
        default_value = "host"
    )]
    pub executor: ExecutorKind,

    /// The kubernetes driver's settings.
    #[command(flatten)]
    pub kubernetes: Kubernetes,

    /// The most bytes of files the host driver's object cache keeps between jobs; after each job
    /// its agent removes the least recently used until it fits.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_OBJECT_CACHE_SIZE",
        default_value_t = DEFAULT_OBJECT_CACHE_SIZE
    )]
    pub object_cache_size: u64,
}

/// The instance name of a runner on the machine `host` that was given none: the host name, or
/// `None` where the server would not take it as an instance name.
pub(crate) fn default_name(host: &str) -> Option<String> {
    instance_name(host).ok()
}

/// An instance name as the server takes one.
fn instance_name(text: &str) -> Result<String, String> {
    if !text.is_empty() && text.len() <= 253 && text.bytes().all(|b| b.is_ascii_graphic()) {
        Ok(text.to_owned())
    } else {
        Err("an instance name is 1 to 253 printable ASCII bytes with no space".to_owned())
    }
}

impl Config {
    /// Parses the process's command line, printing the message and exiting where it is refused,
    /// and where help or the version is asked for.
    #[must_use]
    pub fn from_args() -> Self {
        Self::try_from_args_in(std::env::args_os(), |variable| {
            std::env::var_os(variable).is_some()
        })
        .unwrap_or_else(|error| error.exit())
    }

    /// Parses the command line `args` holds, the first being the program's name, in an
    /// environment where `is_set` tells which variables are set.
    ///
    /// # Errors
    ///
    /// The parser's error, and an error naming a setting the runner no longer takes where `args`
    /// or the environment gives one.
    pub fn try_from_args_in<I, T>(
        args: I,
        is_set: impl Fn(&str) -> bool,
    ) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString>,
    {
        let args: Vec<std::ffi::OsString> = args.into_iter().map(Into::into).collect();
        let words: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        if let Some(message) = removed_setting(&words, is_set) {
            return Err(clap::Error::raw(
                clap::error::ErrorKind::UnknownArgument,
                format!("{message}\n"),
            ));
        }
        Self::try_parse_from(args)
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            command,
            server,
            token_file,
            spiffe_certificate,
            spiffe_key,
            spiffe_bundle,
            server_spiffe_id,
            work_dir,
            job_agent_command,
            job_agent_image,
            job_server_url,
            job_token_file,
            once,
            max_jobs,
            name,
            drain_timeout,
            start_timeout,
            executor,
            kubernetes,
            object_cache_size,
        } = self;
        f.debug_struct("Config")
            .field("command", command)
            .field("server", server)
            .field("token_file", token_file)
            .field("spiffe_certificate", spiffe_certificate)
            .field("spiffe_key", spiffe_key)
            .field("spiffe_bundle", spiffe_bundle)
            .field("server_spiffe_id", server_spiffe_id)
            .field("work_dir", work_dir)
            .field("job_agent_command", job_agent_command)
            .field("job_agent_image", job_agent_image)
            .field("job_server_url", job_server_url)
            .field("job_token_file", job_token_file)
            .field("once", once)
            .field("max_jobs", max_jobs)
            .field("name", name)
            .field("drain_timeout", drain_timeout)
            .field("start_timeout", start_timeout)
            .field("executor", executor)
            .field("kubernetes", kubernetes)
            .field("object_cache_size", object_cache_size)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Config, clap::Error> {
        Config::try_parse_from(std::iter::once("codehub-runner").chain(args.iter().copied()))
    }

    #[test]
    fn a_host_name_the_server_would_refuse_is_no_instance_name() {
        assert_eq!(default_name("runner-1").as_deref(), Some("runner-1"));
        for host in ["", "a b", "\u{b7ec}\u{b108}"] {
            assert_eq!(default_name(host), None, "{host:?}");
        }
    }

    #[test]
    fn a_token_file_is_enough() {
        let config = parse(&["--server", "http://s", "--token-file", "/t", "--once"]).unwrap();
        assert!(config.once);
        assert_eq!(config.token_file, Some(PathBuf::from("/t")));
    }

    #[test]
    fn one_job_and_a_ten_minute_drain_are_the_defaults_and_no_jobs_are_refused() {
        let server = ["--server", "http://s", "--token-file", "/t"];
        let config = parse(&server).unwrap();
        assert_eq!((config.max_jobs.get(), config.drain_timeout), (1, 600));
        assert_eq!(config.name, None);
        assert!(parse(&[&server[..], &["--max-jobs", "0"]].concat()).is_err());
        let set = ["--max-jobs", "3", "--name", "a", "--drain-timeout", "5"];
        let config = parse(&[&server[..], &set].concat()).unwrap();
        assert_eq!((config.max_jobs.get(), config.drain_timeout), (3, 5));
        assert_eq!(config.name.as_deref(), Some("a"));
    }

    #[test]
    fn an_environment_has_ten_minutes_to_start_unless_told_otherwise_and_never_none() {
        let server = ["--server", "http://s", "--token-file", "/t"];
        assert_eq!(parse(&server).unwrap().start_timeout, 600);
        let set = [&server[..], &["--start-timeout", "30"]].concat();
        assert_eq!(parse(&set).unwrap().start_timeout, 30);
        let none = [&server[..], &["--start-timeout", "0"]].concat();
        assert!(parse(&none).is_err());
    }

    #[test]
    fn the_object_cache_keeps_ten_gib_unless_told_otherwise() {
        let server = ["--server", "http://s", "--token-file", "/t"];
        assert_eq!(
            parse(&server).unwrap().object_cache_size,
            10 * 1024 * 1024 * 1024
        );
        let set = [&server[..], &["--object-cache-size", "1024"]].concat();
        assert_eq!(parse(&set).unwrap().object_cache_size, 1024);
    }

    #[test]
    fn refuses_each_removed_setting_of_the_client_credentials_by_name() {
        fn line(extra: &[&str]) -> Vec<String> {
            [
                "codehub-runner",
                "--server",
                "http://s",
                "--token-file",
                "/t",
            ]
            .iter()
            .chain(extra)
            .map(|word| (*word).to_owned())
            .collect()
        }
        let refused = |args: Vec<String>, set: Option<&str>| {
            Config::try_from_args_in(args, |variable| Some(variable) == set)
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default()
        };
        for (flag, variable) in [
            ("--token-endpoint", "CODEHUB_RUNNER_TOKEN_ENDPOINT"),
            ("--client-id", "CODEHUB_RUNNER_CLIENT_ID"),
            ("--client-secret-env", "CODEHUB_RUNNER_CLIENT_SECRET_ENV"),
        ] {
            let named = format!("{flag} ({variable}) is no longer a setting");
            let as_option = refused(line(&[flag, "x"]), None);
            assert!(as_option.contains(&named), "{as_option}");
            let with_equals = format!("{flag}=x");
            let as_equals = refused(line(&[&with_equals]), None);
            assert!(as_equals.contains(&named), "{as_equals}");
            let as_variable = refused(line(&[]), Some(variable));
            assert!(as_variable.contains(&named), "{as_variable}");
            // Only the client secret's setting named another variable, which hid it from jobs.
            let also = "and the variable it named from the runner's environment";
            assert_eq!(
                as_option.contains(also),
                flag == "--client-secret-env",
                "{as_option}"
            );
        }
        // The control: the same line parses beside another variable of the runner.
        assert_eq!(refused(line(&[]), Some("CODEHUB_RUNNER_TOKEN_FILE")), "");
    }

    #[test]
    fn an_svid_comes_whole_with_the_servers_id_and_the_job_agents_url_and_without_a_token() {
        let whole = [
            "--server",
            "https://s:8443",
            "--spiffe-certificate",
            "/c",
            "--spiffe-key",
            "/k",
            "--spiffe-bundle",
            "/b",
            "--server-spiffe-id",
            "spiffe://example.org/runner-api",
            "--job-server-url",
            "http://s:8080",
        ];
        assert!(parse(&whole).is_ok());
        for missing in [
            "--spiffe-key",
            "--spiffe-bundle",
            "--server-spiffe-id",
            "--job-server-url",
        ] {
            let at = whole.iter().position(|word| *word == missing).unwrap();
            let without = [&whole[..at], &whole[at + 2..]].concat();
            assert!(parse(&without).is_err(), "without {missing}");
        }
        let with_token = [&whole[..], &["--token-file", "/t"]].concat();
        assert!(parse(&with_token).is_err());
    }

    #[test]
    fn a_source_of_tokens_is_required_and_only_one_is_allowed() {
        assert!(parse(&["--server", "http://s"]).is_err());
        let both = [
            "--server",
            "https://s:8443",
            "--token-file",
            "/t",
            "--spiffe-certificate",
            "/c",
            "--spiffe-key",
            "/k",
            "--spiffe-bundle",
            "/b",
            "--server-spiffe-id",
            "spiffe://example.org/runner-api",
            "--job-server-url",
            "http://s:8080",
        ];
        assert!(parse(&both).is_err());
    }

    #[test]
    fn the_kubernetes_executor_takes_its_settings_and_defaults_to_the_pods_credentials() {
        let config = parse(&[
            "--server",
            "http://s",
            "--token-file",
            "/t",
            "--executor",
            "kubernetes",
            "--job-agent-image",
            "registry.example/runner@sha256:01",
            "--kubernetes-namespace",
            "jobs",
            "--kubernetes-pool",
            "main",
        ])
        .unwrap();
        assert_eq!(config.executor, ExecutorKind::Kubernetes);
        assert_eq!(
            config.job_agent_image.as_deref(),
            Some("registry.example/runner@sha256:01")
        );
        let kubernetes = config.kubernetes;
        assert_eq!(kubernetes.kubernetes_namespace.as_deref(), Some("jobs"));
        assert_eq!(kubernetes.kubernetes_pool.as_deref(), Some("main"));
        assert_eq!(kubernetes.kubernetes_runtime_class, None);
        assert_eq!(kubernetes.kubernetes_user, 10001);
        assert_eq!(
            (
                kubernetes.kubernetes_cpu.as_str(),
                kubernetes.kubernetes_memory.as_str(),
                kubernetes.kubernetes_ephemeral_storage.as_str()
            ),
            ("1", "2Gi", "10Gi")
        );
        assert_eq!(kubernetes.kubernetes_api_server, None);
        assert_eq!(
            (
                &kubernetes.kubernetes_work_size_limit,
                &kubernetes.kubernetes_cache_size_limit,
                &kubernetes.kubernetes_priority_class_name,
            ),
            (&None, &None, &None)
        );
        assert_eq!(kubernetes.kubernetes_node_selector, None);
        assert_eq!(kubernetes.kubernetes_tolerations, None);
        assert_eq!(kubernetes.kubernetes_affinity, None);
        assert_eq!(
            kubernetes.kubernetes_token_file,
            PathBuf::from("/var/run/secrets/kubernetes.io/serviceaccount/token")
        );
        assert_eq!(
            kubernetes.kubernetes_ca_file,
            PathBuf::from("/var/run/secrets/kubernetes.io/serviceaccount/ca.crt")
        );
        let root = [
            "--server",
            "http://s",
            "--token-file",
            "/t",
            "--kubernetes-user",
            "0",
        ];
        assert!(parse(&root).is_err(), "a job never runs as root");
    }

    #[test]
    fn the_kubernetes_executor_takes_where_its_jobs_run_and_how_much_their_directories_hold() {
        let base = [
            "--server",
            "http://s",
            "--token-file",
            "/t",
            "--executor",
            "kubernetes",
        ];
        let given = [
            "--kubernetes-node-selector",
            r#"{"pool": "jobs"}"#,
            "--kubernetes-tolerations",
            r#"[{"key": "jobs", "operator": "Exists", "effect": "NoSchedule"}]"#,
            "--kubernetes-priority-class-name",
            "codehub-jobs",
            "--kubernetes-work-size-limit",
            "5Gi",
            "--kubernetes-cache-size-limit",
            "2Gi",
            "--kubernetes-affinity",
            r#"{"podAntiAffinity": {"requiredDuringSchedulingIgnoredDuringExecution": []}}"#,
        ];
        let config = parse(&[base.as_slice(), given.as_slice()].concat()).unwrap();
        let kubernetes = config.kubernetes;
        assert_eq!(
            kubernetes.kubernetes_node_selector,
            Some(r#"{"pool": "jobs"}"#.parse().unwrap())
        );
        assert_eq!(
            kubernetes.kubernetes_tolerations,
            Some(
                r#"[{"key": "jobs", "operator": "Exists", "effect": "NoSchedule"}]"#
                    .parse()
                    .unwrap()
            )
        );
        assert_eq!(
            kubernetes.kubernetes_priority_class_name.as_deref(),
            Some("codehub-jobs")
        );
        assert_eq!(
            kubernetes.kubernetes_work_size_limit.as_deref(),
            Some("5Gi")
        );
        assert_eq!(
            kubernetes.kubernetes_cache_size_limit.as_deref(),
            Some("2Gi")
        );
        assert_eq!(
            kubernetes.kubernetes_affinity,
            Some(
                r#"{"podAntiAffinity": {"requiredDuringSchedulingIgnoredDuringExecution": []}}"#
                    .parse()
                    .unwrap()
            )
        );
        // A selector that is not a JSON object of strings is refused where it is read.
        let not_json = ["--kubernetes-node-selector", "pool=jobs"];
        assert!(parse(&[base.as_slice(), not_json.as_slice()].concat()).is_err());
        // So is an affinity holding a name outside its three kinds, and one that is no object.
        for affinity in [
            r#"{"podAntiAffinity": {}, "topologyKey": "kubernetes.io/hostname"}"#,
            r#"[{"podAntiAffinity": {}}]"#,
        ] {
            let refused = ["--kubernetes-affinity", affinity];
            assert!(
                parse(&[base.as_slice(), refused.as_slice()].concat()).is_err(),
                "{affinity}"
            );
        }
    }

    #[test]
    fn the_host_executor_is_the_default_and_unknown_executors_are_refused() {
        let config = parse(&["--server", "http://s", "--token-file", "/t"]).unwrap();
        assert_eq!(config.executor, ExecutorKind::Host);
        let unknown = [
            "--server",
            "http://s",
            "--token-file",
            "/t",
            "--executor",
            "x",
        ];
        assert!(parse(&unknown).is_err());
    }

    #[test]
    fn the_job_agent_is_started_as_job_agent_with_its_token_in_the_contract_file() {
        let config = parse(&["--server", "http://s", "--token-file", "/t"]).unwrap();
        assert_eq!(config.job_agent_command, "job-agent");
        assert_eq!(config.job_server_url, None);
        assert_eq!(config.job_token_file, "/run/codehub/job-token");
        let config = parse(&[
            "--server",
            "http://s",
            "--token-file",
            "/t",
            "--job-agent-command",
            "/opt/job-agent",
            "--job-server-url",
            "http://inside",
            "--job-token-file",
            "",
        ])
        .unwrap();
        assert_eq!(config.job_agent_command, "/opt/job-agent");
        assert_eq!(config.job_server_url.as_deref(), Some("http://inside"));
        assert_eq!(config.job_token_file, "");
    }

    #[test]
    fn run_job_is_no_longer_a_mode_of_the_runner() {
        assert!(parse(&["run-job", "--server", "http://s", "--job", "7"]).is_err());
    }

    #[test]
    fn check_executor_needs_neither_a_server_nor_credentials() {
        let config = parse(&["check-executor", "--command", "echo x"]).unwrap();
        let Some(Command::CheckExecutor(check)) = config.command else {
            panic!("the subcommand is parsed");
        };
        assert_eq!(check.command, "echo x");
        assert_eq!(check.timeout, 600);
        assert_eq!(check.executor, ExecutorKind::Host);
        assert!(config.server.is_none());
        assert!(
            parse(&["check-executor"]).is_err(),
            "the command is required"
        );
        assert!(parse(&["check-executor", "--command", "x", "--timeout", "0"]).is_err());
    }
}
