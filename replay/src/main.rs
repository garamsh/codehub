//! `replay`: lands the commits of a Git branch in a codehub repository and reports how the two
//! sides compare (issue #515).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use replay::Stop;
use replay::codehub::Codehub;
use replay::engine::{Replay, Wait};
use replay::git::Repository;
use replay::github::Github;
use replay::record::{self, Event, Record};
use replay::report::report;
use replay::targets;
use replay::token::Token;

#[derive(Parser)]
#[command(name = "replay")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Lands the commits from --from to --to along first parents, then with --follow every new
    /// one.
    Run {
        // Boxed: `Run` would else be far larger than the other command.
        #[command(flatten)]
        server: Box<Server>,
        /// The local clone of the GitHub side.
        #[arg(long)]
        clone: PathBuf,
        /// The commit whose whole folder seeds the codehub repository.
        #[arg(long)]
        from: String,
        /// The branch or commit to replay to.
        #[arg(long, default_value = "origin/main")]
        to: String,
        /// Fetches origin and lands what is new on --to, until interrupted.
        #[arg(long)]
        follow: bool,
        /// The seconds between two looks of --follow.
        #[arg(long, default_value_t = 15)]
        interval: u64,
        /// Waits for the checks of each landing before the next commit, and records them.
        #[arg(long)]
        wait_checks: bool,
        /// The seconds between two looks at the checks.
        #[arg(long, default_value_t = 5)]
        check_poll: u64,
        /// The most seconds one landing's checks are waited for.
        #[arg(long, default_value_t = 14400)]
        check_limit: u64,
        /// A file codehub holds besides Git's, as `<path>=<local file>`; seeded with --from and
        /// left out of every comparison.
        #[arg(long)]
        extra: Vec<String>,
        /// The checks' makefile: the targets it lists per check are looked for in each commit's
        /// `Makefile`, and those lacking recorded.
        #[arg(long)]
        check_targets: Option<PathBuf>,
        /// The commit the server at --server was built from, for the report to name.
        #[arg(long)]
        server_commit: Option<String>,
    },
    /// Prints the comparison table over the records of one or more batches.
    Report {
        /// The record of a batch; given once for each.
        #[arg(long, required = true)]
        record: Vec<PathBuf>,
        /// The GitHub repository, as `owner/name`.
        #[arg(long)]
        github: String,
        /// The workflow that is the GitHub repository's check.
        #[arg(long, default_value = ".github/workflows/ci.yml")]
        workflow: String,
        /// The file GitHub's side is kept in: what it holds is not asked for again.
        #[arg(long)]
        facts: Option<PathBuf>,
        /// The seconds waited before each call to GitHub; 8 keeps under 500 an hour.
        #[arg(long, default_value_t = 8)]
        pace: u64,
        /// The clone, --from and --to of the replay: the commits between that no record holds
        /// are counted as cut off.
        #[arg(long, requires_all = ["from", "to"])]
        clone: Option<PathBuf>,
        /// The commit the first batch was seeded with.
        #[arg(long, requires = "clone")]
        from: Option<String>,
        /// The last commit that was to be replayed.
        #[arg(long, requires = "clone")]
        to: Option<String>,
    },
}

#[derive(Args)]
struct Server {
    /// The base URL of codehub.
    #[arg(long, env = "CODEHUB_SERVER")]
    server: String,
    /// The organisation and repository, as `<org>/<repo>`.
    #[arg(long)]
    repository: String,
    /// The file the access token is read from before each step.
    #[arg(long, env = "CH_TOKEN_FILE", required_unless_present = "ch_login")]
    token_file: Option<PathBuf>,
    /// The `ch` whose login is used instead: `ch login` and `ch use` were run before.
    #[arg(long, value_name = "CH", conflicts_with = "token_file")]
    ch_login: Option<PathBuf>,
    /// The record of the replay; a later run resumes from it.
    #[arg(long)]
    record: PathBuf,
}

impl Server {
    fn codehub(&self) -> Result<Codehub, Stop> {
        let (organisation, repository) = self
            .repository
            .split_once('/')
            .ok_or_else(|| Stop::Failed("--repository is <org>/<repo>".to_owned()))?;
        Ok(Codehub::new(
            self.server.trim_end_matches('/').to_owned(),
            organisation.to_owned(),
            repository.to_owned(),
        ))
    }

    fn token(&self) -> Result<Token, Stop> {
        if let Some(file) = &self.token_file {
            return Ok(Token::File(file.clone()));
        }
        let state = ch::state::path(
            std::env::var_os("XDG_CONFIG_HOME"),
            std::env::var_os("HOME"),
        )
        .ok_or_else(|| Stop::Failed("neither XDG_CONFIG_HOME nor HOME is set".to_owned()))?;
        let program = self
            .ch_login
            .clone()
            .ok_or_else(|| Stop::Failed("--token-file or --ch-login is needed".to_owned()))?;
        Ok(Token::Ch { program, state })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run(Cli::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(stop) => {
            eprintln!("replay: {stop}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), Stop> {
    match cli.command {
        Command::Run {
            server,
            clone,
            from,
            to,
            follow,
            interval,
            wait_checks,
            check_poll,
            check_limit,
            extra,
            check_targets,
            server_commit,
        } => {
            let mut extras = BTreeMap::new();
            for one in extra {
                let (path, file) = one
                    .split_once('=')
                    .ok_or_else(|| Stop::Failed("--extra is <path>=<file>".to_owned()))?;
                extras.insert(path.to_owned(), std::fs::read(file)?);
            }
            let wait = wait_checks.then(|| Wait {
                every: Duration::from_secs(check_poll),
                limit: Duration::from_secs(check_limit),
            });
            let mut replay = Replay::new(
                Repository::new(clone),
                server.codehub()?,
                server.token()?,
                wait,
                Record::open(&server.record)?,
                extras,
            );
            replay.server = server_commit;
            if let Some(makefile) = check_targets {
                replay.targets = targets::of_checks(&std::fs::read_to_string(makefile)?);
            }
            if follow {
                replay.git.fetch("origin").await?;
            }
            let commits = replay.git.first_parents(&from, &to).await?;
            replay.run(&commits).await?;
            if follow {
                loop {
                    tokio::time::sleep(Duration::from_secs(interval)).await;
                    // A fetch that fails is tried again at the next look.
                    if let Err(stop) = replay.git.fetch("origin").await {
                        eprintln!("replay: {stop}");
                    }
                    let commits = replay.git.first_parents(&from, &to).await?;
                    replay.run(&commits).await?;
                }
            }
            Ok(())
        }
        Command::Report {
            record,
            github,
            workflow,
            facts,
            pace,
            clone,
            from,
            to,
        } => {
            let mut range = Vec::new();
            if let (Some(clone), Some(from), Some(to)) = (clone, from, to) {
                range = Repository::new(clone).first_parents(&from, &to).await?;
                // The first is the seed.
                range.drain(..range.len().min(1));
            }
            let batches = record
                .iter()
                .map(|path| record::read(path))
                .collect::<Result<Vec<_>, _>>()?;
            let commits: Vec<&str> = batches
                .iter()
                .flatten()
                .filter_map(|event| match event {
                    Event::Landed { commit, .. } | Event::Refused { commit, .. } => {
                        Some(commit.as_str())
                    }
                    Event::Start { .. }
                    | Event::Absent { .. }
                    | Event::Unavailable { .. }
                    | Event::Checked { .. } => None,
                })
                .collect();
            let github = Github {
                program: "gh".into(),
                repository: github,
                workflow,
                pace: Duration::from_secs(pace),
            };
            let facts = github.facts(&commits, facts.as_deref()).await?;
            print!("{}", report(&batches, &facts, &range));
            Ok(())
        }
    }
}
