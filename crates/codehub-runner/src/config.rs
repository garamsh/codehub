//! The runner's settings, read from flags and the environment.

use std::fmt;
use std::path::PathBuf;

use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};

/// The default bound of the object cache in bytes, 10 GiB.
pub const DEFAULT_OBJECT_CACHE_SIZE: u64 = 10 * 1024 * 1024 * 1024;

/// Where the runner runs a job's command.
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum ExecutorKind {
    /// As a process of this machine.
    Host,
}

/// What the runner does instead of claiming jobs.
#[derive(Subcommand, Debug)]
pub enum Command {
    /// The job agent: runs one job through the job API, inside the environment an isolating
    /// driver made for it.
    RunJob(RunJob),
    /// Runs one job with no files and a given command through the configured executor, with no
    /// server, and exits with the command's code.
    CheckExecutor(Box<CheckExecutor>),
}

/// The settings of `run-job`: what the environment contract gives the job agent.
#[derive(Args, Clone, Debug)]
pub struct RunJob {
    /// The server's base URL; where absent, the job is read from the description file.
    #[arg(long, env = "CODEHUB_SERVER")]
    pub server: Option<String>,

    /// The job's number.
    #[arg(long, env = "CODEHUB_JOB")]
    pub job: Option<u64>,

    /// The file holding the job token.
    #[arg(long, default_value = "/run/codehub/job-token")]
    pub token_file: PathBuf,

    /// The job description that `check-executor` places where no server is given.
    #[arg(long, default_value = "/run/codehub/job.json")]
    pub description: PathBuf,

    /// Where the end of the output is written where no server is given.
    #[arg(long, default_value = "/dev/termination-log")]
    pub termination_log: PathBuf,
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
        default_value_t = crate::check_executor::DEFAULT_TIMEOUT_SECONDS,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    pub timeout: u64,

    /// Where the job's directories are made, for the host executor; the system's temporary
    /// directory where absent.
    #[arg(long, env = "CODEHUB_RUNNER_WORK_DIR")]
    pub work_dir: Option<PathBuf>,

    /// The most bytes of objects the runner keeps between jobs under the work directory, for the
    /// host executor; the least recently used are removed after each job.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_OBJECT_CACHE_SIZE",
        default_value_t = DEFAULT_OBJECT_CACHE_SIZE
    )]
    pub object_cache_size: u64,

    /// Where the job's command runs.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_EXECUTOR",
        value_enum,
        default_value = "host"
    )]
    pub executor: ExecutorKind,
}

/// The runner's settings.
#[derive(Parser)]
#[command(
    name = "codehub-runner",
    about = "Runs the checks of a codehub server on this machine",
    subcommand_negates_reqs = true,
    group = ArgGroup::new("credentials").required(true).args(["token_file", "token_endpoint"]),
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

    /// The OAuth token endpoint to ask for tokens with the client-credentials grant.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_TOKEN_ENDPOINT",
        requires_all = ["client_id", "client_secret_env"]
    )]
    pub token_endpoint: Option<String>,

    /// The OAuth client id.
    #[arg(long, env = "CODEHUB_RUNNER_CLIENT_ID", requires = "token_endpoint")]
    pub client_id: Option<String>,

    /// The name of the environment variable that holds the OAuth client secret.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_CLIENT_SECRET_ENV",
        requires = "token_endpoint"
    )]
    pub client_secret_env: Option<String>,

    /// Where jobs' directories are made; the system's temporary directory where absent.
    #[arg(long, env = "CODEHUB_RUNNER_WORK_DIR")]
    pub work_dir: Option<PathBuf>,

    /// The most bytes of objects the runner keeps between jobs under the work directory, for the
    /// host executor; the least recently used are removed after each job.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_OBJECT_CACHE_SIZE",
        default_value_t = DEFAULT_OBJECT_CACHE_SIZE
    )]
    pub object_cache_size: u64,

    /// Claim once, run the job it returns, and exit.
    #[arg(long)]
    pub once: bool,

    /// Where a job's command runs.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_EXECUTOR",
        value_enum,
        default_value = "host"
    )]
    pub executor: ExecutorKind,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            command,
            server,
            token_file,
            token_endpoint,
            client_id,
            client_secret_env,
            work_dir,
            object_cache_size,
            once,
            executor,
        } = self;
        f.debug_struct("Config")
            .field("command", command)
            .field("server", server)
            .field("token_file", token_file)
            .field("token_endpoint", token_endpoint)
            .field("client_id", client_id)
            .field("client_secret_env", client_secret_env)
            .field("work_dir", work_dir)
            .field("object_cache_size", object_cache_size)
            .field("once", once)
            .field("executor", executor)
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
    fn a_token_file_is_enough() {
        let config = parse(&["--server", "http://s", "--token-file", "/t", "--once"]).unwrap();
        assert!(config.once);
        assert_eq!(config.token_file, Some(PathBuf::from("/t")));
    }

    #[test]
    fn a_token_endpoint_needs_its_client() {
        let args = ["--server", "http://s", "--token-endpoint", "http://t"];
        assert!(parse(&args).is_err());
        let full = [
            "--server",
            "http://s",
            "--token-endpoint",
            "http://t",
            "--client-id",
            "id",
            "--client-secret-env",
            "SECRET",
        ];
        assert!(parse(&full).is_ok());
    }

    #[test]
    fn the_client_credentials_come_whole() {
        let without_secret = [
            "--server",
            "http://s",
            "--token-endpoint",
            "http://t",
            "--client-id",
            "id",
        ];
        assert!(parse(&without_secret).is_err());
        let without_id = [
            "--server",
            "http://s",
            "--token-endpoint",
            "http://t",
            "--client-secret-env",
            "S",
        ];
        assert!(parse(&without_id).is_err());
    }

    #[test]
    fn a_source_of_tokens_is_required_and_only_one_is_allowed() {
        assert!(parse(&["--server", "http://s"]).is_err());
        let both = [
            "--server",
            "http://s",
            "--token-file",
            "/t",
            "--token-endpoint",
            "http://t",
            "--client-id",
            "id",
            "--client-secret-env",
            "S",
        ];
        assert!(parse(&both).is_err());
    }

    #[test]
    fn the_host_executor_is_the_default_and_the_only_one_known() {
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
    fn run_job_needs_no_runner_setting_and_reads_the_contract_paths() {
        let config = parse(&["run-job", "--server", "http://s", "--job", "7"]).unwrap();
        let Some(Command::RunJob(agent)) = config.command else {
            panic!("the subcommand is parsed");
        };
        assert_eq!(agent.job, Some(7));
        assert_eq!(agent.token_file, PathBuf::from("/run/codehub/job-token"));
        assert!(parse(&["run-job", "--job", "seven"]).is_err());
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
