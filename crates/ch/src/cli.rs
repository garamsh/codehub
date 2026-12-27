//! The command line: the verbs of ADR 0025 and their arguments.

use std::path::PathBuf;

use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};

use crate::state::RepositoryRef;
use crate::token::{ClientCredentials, Exchange, Secret, Source};

const EXIT_CODES: &str = "\
Exit codes:
  0  Success
  1  Any other failure
  2  Usage
  3  Not logged in, or the server answered 401
  4  Landing rejected: 409 or 403 on land; or checks --wait ended with a blocking check
     that did not pass, or timed out; or a write refused because a precondition it
     carried no longer held: 409 on edit's stage. Read it by the verb that ran
  5  Denied or not found on any other operation: 403 or 404

`run` exits with the command's own code, or with:
  122  The command ended but a write was denied, so its changes were not written back
  123  The command ended but the workspace moved or its instance closed, so its changes
       were not written back
  124  The run timed out or was cancelled
  125  `ch` or the server failed before the command could run, a refusal included
  126  Something failed after the command started: the executor failed, the run's output
       could not be read, or `ch` lost the run";

/// The `ch` command line.
#[derive(Debug, Parser)]
#[command(
    name = "ch",
    version,
    about,
    after_help = EXIT_CODES,
    arg_required_else_help = true
)]
pub struct Cli {
    /// Print JSON instead of text.
    #[arg(long, global = true)]
    pub json: bool,
    /// Where the token and the server come from, other than `ch login`.
    #[command(flatten)]
    pub credentials: Credentials,
    /// The verb.
    #[command(subcommand)]
    pub command: Command,
}

/// Where `ch` takes its token and server from instead of `ch login` (ADR 0031). With a token
/// source `ch` reads the token on every invocation, does no login, and neither reads nor writes
/// the token in its state file.
#[derive(Clone, Debug, Args)]
pub struct Credentials {
    /// Read the token from this file; surrounding whitespace is trimmed.
    #[arg(
        long,
        global = true,
        env = "CH_TOKEN_FILE",
        value_name = "PATH",
        conflicts_with = "token_env"
    )]
    pub token_file: Option<PathBuf>,
    /// Read the token from the environment variable of this name.
    #[arg(long, global = true, env = "CH_TOKEN_ENV", value_name = "NAME")]
    pub token_env: Option<String>,
    /// The server's base URL, instead of the one `ch login` stored.
    #[arg(long = "server", global = true, env = "CH_SERVER", value_name = "URL")]
    pub server_url: Option<String>,
    /// Exchange the token at this token endpoint (RFC 8693); needs a token source and
    /// `--exchange-audience`. The exchanged token is held in memory only.
    #[arg(
        long,
        global = true,
        env = "CH_EXCHANGE_ENDPOINT",
        value_name = "URL",
        requires = "exchange_audience"
    )]
    pub exchange_endpoint: Option<String>,
    /// The audience of the exchanged token.
    #[arg(
        long,
        global = true,
        env = "CH_EXCHANGE_AUDIENCE",
        value_name = "AUDIENCE",
        requires = "exchange_endpoint"
    )]
    pub exchange_audience: Option<String>,
    /// The client identifier to authenticate as at the token endpoint, by HTTP Basic.
    #[arg(
        long,
        global = true,
        env = "CH_EXCHANGE_CLIENT_ID",
        value_name = "ID",
        requires_all = ["exchange_client_secret", "exchange_endpoint"]
    )]
    pub exchange_client_id: Option<String>,
    /// The client secret to authenticate with at the token endpoint.
    #[arg(
        long,
        global = true,
        env = "CH_EXCHANGE_CLIENT_SECRET",
        hide_env_values = true,
        value_name = "SECRET",
        requires = "exchange_client_id"
    )]
    pub exchange_client_secret: Option<Secret>,
}

impl Cli {
    /// Parses `args`, and refuses an exchange without a token source: clap cannot require one of
    /// two global options.
    ///
    /// # Errors
    ///
    /// The usage error, where the arguments do not parse or an exchange has no token source.
    pub fn try_parse_checked<I: IntoIterator<Item = std::ffi::OsString>>(
        args: I,
    ) -> Result<Self, clap::Error> {
        let cli = Self::try_parse_from(args)?;
        if cli.credentials.exchange_endpoint.is_some() && cli.credentials.source().is_none() {
            return Err(Self::command().error(
                clap::error::ErrorKind::MissingRequiredArgument,
                "--exchange-endpoint needs a token source: --token-file or --token-env",
            ));
        }
        Ok(cli)
    }
}

impl Credentials {
    /// The token source, where one is given.
    #[must_use]
    pub fn source(&self) -> Option<Source> {
        match (&self.token_file, &self.token_env) {
            (Some(path), _) => Some(Source::File(path.clone())),
            (None, Some(name)) => Some(Source::Variable(name.clone())),
            (None, None) => None,
        }
    }

    /// The exchange, where an endpoint and an audience are given.
    #[must_use]
    pub fn exchange(&self) -> Option<Exchange> {
        let endpoint = self.exchange_endpoint.clone()?;
        let audience = self.exchange_audience.clone()?;
        let client = match (&self.exchange_client_id, &self.exchange_client_secret) {
            (Some(id), Some(secret)) => Some(ClientCredentials {
                id: id.clone(),
                secret: secret.clone(),
            }),
            (Some(_), None) | (None, Some(_)) | (None, None) => None,
        };
        Some(Exchange {
            endpoint,
            audience,
            client,
        })
    }
}

/// A verb.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Log in to a server through its identity issuer.
    Login(Login),
    /// Select the repository later verbs act on.
    Use {
        /// The repository, as `<org>/<repo>`.
        repository: RepositoryRef,
    },
    /// Stage a file, or its deletion, in a draft.
    Put(Put),
    /// Land a draft, or the workspace of the view the working directory is in.
    Land(Land),
    /// Close a draft without landing it, or the workspace of the view the working directory is in.
    Discard(Discard),
    /// List the paths of the repository's `main`, one per line.
    Find(Find),
    /// Replace exact text in one file of a draft.
    Edit(Edit),
    /// Open a workspace as a view in an empty or absent directory.
    Open(Open),
    /// List the paths the view's workspace changes.
    Status,
    /// Show the view's changes against its base, as the server computes them.
    Diff {
        /// Limit the diff to this path of the repository.
        path: Option<String>,
    },
    /// Set the description of the view's workspace, which a landing without a message takes.
    Describe {
        /// The description.
        message: String,
    },
    /// Return a path to the base's content, in the workspace and in the view.
    Restore {
        /// The path of the repository.
        path: String,
    },
    /// List the versions of a file, newest first.
    Log {
        /// The file's path.
        path: String,
        /// Follow only the first version each version was made from.
        #[arg(long)]
        first_parent: bool,
    },
    /// Name the changeset, time and author that introduced each line of a file.
    Blame {
        /// The file's path.
        path: String,
        /// The changeset to read at; `main` where absent.
        #[arg(long, value_name = "CHANGESET")]
        at: Option<String>,
    },
    /// Write a file's bytes to stdout.
    Read {
        /// The file's path.
        path: String,
    },
    /// Act on organisations.
    Org {
        /// The verb.
        #[command(subcommand)]
        command: OrgCommand,
    },
    /// Act on repositories.
    Repo {
        /// The verb.
        #[command(subcommand)]
        command: RepoCommand,
    },
    /// Act on the members of the selected repository's organisation.
    Member {
        /// The verb.
        #[command(subcommand)]
        command: MemberCommand,
    },
    /// Act on the runners of the selected repository's organisation.
    Runner {
        /// The verb.
        #[command(subcommand)]
        command: RunnerCommand,
    },
    /// Act on the runner pools of the selected repository's organisation.
    Pool {
        /// The verb.
        #[command(subcommand)]
        command: PoolCommand,
    },
    /// Run a command on a runner against the workspace, write its changes back, and exit with its
    /// code (122 to 126 where `ch` has something to say; see the exit codes below).
    Run(Run),
    /// Download a file, or the files under a directory, of a run's output tree.
    Fetch(Fetch),
    /// Show the check results of a changeset of the selected repository, and `last-green`; or, with
    /// `plan`, what landing a draft would do about each check.
    Checks(Checks),
    /// Create or move the release ref `release/<name>` of the selected repository, or delete it.
    Release(Release),
    /// List the refs of the selected repository: name, changeset and, where it names one, folder.
    Refs,
}

/// Arguments of `release`.
#[derive(Debug, Args)]
pub struct Release {
    /// The name after `release/`; may hold `/`.
    pub name: String,
    /// The changeset to point at; where absent, `last-green`, or that of the ref's folder.
    pub changeset: Option<String>,
    /// When creating the ref, bound it by this folder's last-green.
    #[arg(long, value_name = "FOLDER")]
    pub folder: Option<String>,
    /// Delete the ref.
    #[arg(long, conflicts_with_all = ["changeset", "folder"])]
    pub delete: bool,
}

/// Arguments of `checks`.
#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct Checks {
    /// The verb; the results of a changeset where absent.
    #[command(subcommand)]
    pub command: Option<ChecksCommand>,
    /// The changeset; defaults to the head of `main`.
    pub changeset: Option<String>,
    /// Poll until every check has ended; exit 0 if every blocking check passed, else 4.
    #[arg(long)]
    pub wait: bool,
    /// With --wait, give up after this many seconds.
    #[arg(long, requires = "wait", default_value_t = 600, value_name = "SECONDS")]
    pub timeout: u64,
    /// With --wait, how long to sleep between polls, in milliseconds.
    #[arg(
        long,
        hide = true,
        requires = "wait",
        default_value_t = 2000,
        value_name = "MILLISECONDS"
    )]
    pub poll_interval_ms: u64,
}

/// A verb on checks.
#[derive(Debug, Subcommand)]
pub enum ChecksCommand {
    /// Print each check landing a draft would run or take from the cache, in `needs` order, and why.
    /// In a view, the view's draft after its edits are sent; elsewhere the draft named.
    Plan {
        /// The draft, outside a view.
        #[arg(long, default_value = "default")]
        draft: String,
    },
}

/// A verb on runners.
#[derive(Debug, Subcommand)]
pub enum RunnerCommand {
    /// Register a principal as a runner of the organisation, or a workload by its SPIFFE ID, and
    /// print the registration's id.
    Register {
        /// The runner's principal id, which `ch login` prints for the runner's own identity.
        #[arg(required_unless_present = "spiffe_id")]
        principal: Option<String>,
        /// The SPIFFE ID of the runner's X.509-SVID, as `spiffe://example.org/runner/linux`, in
        /// place of a principal id: the server makes the runner's principal and links the ID to
        /// it, and the runner calls over the server's SPIFFE mTLS listener.
        #[arg(long, conflicts_with = "principal")]
        spiffe_id: Option<String>,
        /// A label the runner offers; a job runs only on a runner offering all of its labels.
        #[arg(long = "label")]
        labels: Vec<String>,
        /// Register for this repository of the organisation only.
        #[arg(long = "repo", conflicts_with = "pool")]
        repository: Option<String>,
        /// Register into this pool.
        #[arg(long)]
        pool: Option<String>,
    },
    /// List the organisation's runners: id, scope, principal id and labels.
    List,
    /// Remove a registration.
    Remove {
        /// The registration's id.
        id: u64,
    },
}

/// A verb on runner pools.
#[derive(Debug, Subcommand)]
pub enum PoolCommand {
    /// Make a pool.
    Create {
        /// The pool's name.
        name: String,
        /// What the pool admits.
        #[command(flatten)]
        rules: PoolArguments,
    },
    /// Replace what a pool admits.
    Change {
        /// The pool's name.
        name: String,
        /// What the pool admits.
        #[command(flatten)]
        rules: PoolArguments,
    },
    /// List the organisation's pools: name, kinds, least isolation and repository ids.
    List,
    /// Remove a pool that has no registrations.
    Remove {
        /// The pool's name.
        name: String,
    },
}

/// What a pool admits.
#[derive(Debug, Args)]
pub struct PoolArguments {
    /// A repository the pool admits; without any it admits all of them.
    #[arg(long = "repo")]
    pub repositories: Vec<String>,
    /// The kinds of job: checks, runs or both.
    #[arg(long, value_parser = ["checks", "runs", "both"])]
    pub kinds: String,
    /// The weakest isolation a runner may state: none, container or vm.
    #[arg(long, value_parser = ["none", "container", "vm"])]
    pub isolation: String,
}

/// Arguments of `login`.
#[derive(Debug, Args)]
pub struct Login {
    /// The server's base URL.
    pub server: String,
    /// The identity issuer's URL.
    #[arg(long)]
    pub issuer: String,
    /// The client id to log in as.
    #[arg(long, default_value = "ch")]
    pub client_id: String,
}

/// Arguments of `put`.
#[derive(Debug, Args)]
pub struct Put {
    /// The path in the repository.
    pub path: String,
    /// The local file whose bytes to stage.
    #[arg(required_unless_present = "delete", conflicts_with = "delete")]
    pub file: Option<PathBuf>,
    /// Stage the file with the executable bit.
    #[arg(long, conflicts_with = "delete")]
    pub executable: bool,
    /// Stage the deletion of the path.
    #[arg(long)]
    pub delete: bool,
    /// The draft to stage in.
    #[arg(long, default_value = "default")]
    pub draft: String,
}

/// Arguments of `find`.
#[derive(Debug, Args)]
pub struct Find {
    /// A pattern in the gitignore syntax a path, or a directory above it, matches; every path
    /// where absent.
    pub pattern: Option<String>,
    /// List only the files under this path of the repository.
    #[arg(long, default_value = "")]
    pub prefix: String,
}

/// Arguments of `edit`.
#[derive(Debug, Args)]
pub struct Edit {
    /// The path in the repository.
    pub path: String,
    /// The exact text to replace; it occurs once, unless --all is given.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    pub old: String,
    /// The text to put in its place.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    pub new: String,
    /// Replace every occurrence.
    #[arg(long)]
    pub all: bool,
    /// The draft to stage the result in.
    #[arg(long, default_value = "default")]
    pub draft: String,
}

/// Arguments of `land`.
#[derive(Debug, Args)]
pub struct Land {
    /// The landing message; required outside a view, and in one it defaults to the description.
    #[arg(short, long)]
    pub message: Option<String>,
    /// The draft to land; in a view the view's draft is landed.
    #[arg(long, default_value = "default")]
    pub draft: String,
}

/// Arguments of `discard`.
#[derive(Debug, Args)]
pub struct Discard {
    /// The draft to discard; in a view the view's draft is discarded.
    #[arg(long, default_value = "default")]
    pub draft: String,
}

/// Arguments of `run`.
#[derive(Debug, Args)]
pub struct Run {
    /// The workspace to run in; in a view the view's draft, and otherwise `default`.
    #[arg(long)]
    pub draft: Option<String>,
    /// Send only the files under this path of the repository; in a view the view's prefix.
    #[arg(long)]
    pub prefix: Option<String>,
    /// A path where the run's changes may add files; repeatable.
    #[arg(long = "add", value_name = "PATH")]
    pub add: Vec<String>,
    /// A path whose files make the run's output tree; repeatable.
    #[arg(long = "output", value_name = "PATH")]
    pub outputs: Vec<String>,
    /// The command; its words are joined with spaces into one shell command.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// Arguments of `fetch`.
#[derive(Debug, Args)]
pub struct Fetch {
    /// The path in the run's output tree: a file, or a directory to take every file under.
    pub path: String,
    /// Where to write it; defaults to the path's last component in the current directory.
    pub destination: Option<PathBuf>,
    /// The workspace whose latest ended run to take; in a view the view's draft, and otherwise
    /// `default`.
    #[arg(long, conflicts_with = "run")]
    pub draft: Option<String>,
    /// The run to take, instead of the workspace's latest ended one.
    #[arg(long, value_name = "ID")]
    pub run: Option<u64>,
}

/// Arguments of `open`.
#[derive(Debug, Args)]
pub struct Open {
    /// The directory to write the view into; it is empty or does not exist.
    pub directory: PathBuf,
    /// The workspace to open.
    #[arg(long, default_value = "default")]
    pub draft: String,
    /// Limit the view, and its snapshots, to the files under this path of the repository.
    #[arg(long, default_value = "")]
    pub prefix: String,
}

/// A verb on organisations.
#[derive(Debug, Subcommand)]
pub enum OrgCommand {
    /// Create an organisation.
    Create {
        /// The organisation's name.
        organisation: String,
    },
    /// Delete an organisation and its repositories; undelete it until the purge is due.
    Delete {
        /// The organisation's name.
        organisation: String,
    },
    /// Undelete an organisation and the repositories deleted with it.
    Undelete {
        /// The organisation's name.
        organisation: String,
    },
}

/// A verb on repositories.
#[derive(Debug, Subcommand)]
pub enum RepoCommand {
    /// Create a repository.
    Create {
        /// The repository, as `<org>/<repo>`.
        repository: RepositoryRef,
    },
    /// List the repositories of an organisation that the caller may read, one per line: name, id,
    /// whether it is public and the changeset its `main` points at.
    List {
        /// The organisation's name.
        organisation: String,
    },
    /// Print a repository's identity, which a job identity token's `sub` carries.
    Show {
        /// The repository, as `<org>/<repo>`.
        repository: RepositoryRef,
    },
    /// Delete a repository; undelete it until the purge is due.
    Delete {
        /// The repository, as `<org>/<repo>`.
        repository: RepositoryRef,
    },
    /// Undelete a repository.
    Undelete {
        /// The repository, as `<org>/<repo>`.
        repository: RepositoryRef,
    },
}

/// A member's role in an organisation.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Role {
    /// May manage members.
    Admin,
    /// May use what its grants cover.
    Member,
}

/// A verb on members.
#[derive(Debug, Subcommand)]
pub enum MemberCommand {
    /// Make a principal a member of the organisation, and grant it access to the repository.
    Add {
        /// The member's principal id, which `ch login` prints for the member's own identity.
        principal: String,
        /// The role in the organisation.
        #[arg(long, value_enum, default_value = "member")]
        role: Role,
        /// A prefix to grant read access to; empty for the whole repository.
        #[arg(long)]
        read: Vec<String>,
        /// A prefix to grant write access to; empty for the whole repository.
        #[arg(long)]
        write: Vec<String>,
        /// Grant the right to run commands on the organisation's runners against the caller's
        /// workspace; for the whole repository only.
        #[arg(long)]
        run: bool,
        /// Grant the right to pull the repository's images from the registry; for the whole
        /// repository only.
        #[arg(long)]
        image_pull: bool,
        /// Grant the right to push the repository's images to the registry; for the whole
        /// repository only.
        #[arg(long)]
        image_push: bool,
        /// Grant the right to create, move and delete the repository's release refs; for the
        /// whole repository only.
        #[arg(long)]
        release: bool,
        /// Grant the right to create, move and delete the repository's proposal refs, and to work
        /// in a draft on the paths the member may read; for the whole repository only.
        #[arg(long)]
        propose: bool,
        /// Grant the right to set, replace, remove and list the repository's job secrets, whose
        /// values are never read back; for the whole repository only.
        #[arg(long)]
        secrets: bool,
    },
    /// Remove a member, or only the grants named.
    Remove {
        /// The member's principal id.
        principal: String,
        /// A read grant to remove.
        #[arg(long)]
        read: Vec<String>,
        /// A write grant to remove.
        #[arg(long)]
        write: Vec<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("ch").chain(args.iter().copied()))
    }

    #[test]
    fn defaults_the_draft_and_takes_a_short_message() {
        let cli = parse(&["land", "-m", "text"]).unwrap();
        let Command::Land(land) = cli.command else {
            panic!("not land");
        };
        assert_eq!(
            (land.message.as_deref(), land.draft.as_str()),
            (Some("text"), "default")
        );
    }

    #[test]
    fn takes_json_before_or_after_the_verb() {
        assert!(parse(&["--json", "log", "a"]).unwrap().json);
        assert!(parse(&["log", "a", "--json"]).unwrap().json);
    }

    #[test]
    fn puts_a_file_or_a_deletion_and_not_both() {
        assert!(parse(&["put", "a", "f"]).is_ok());
        assert!(parse(&["put", "--delete", "a"]).is_ok());
        assert!(parse(&["put", "a"]).is_err());
        assert!(parse(&["put", "--delete", "a", "f"]).is_err());
        assert!(parse(&["put", "--delete", "--executable", "a"]).is_err());
    }

    #[test]
    fn takes_repeated_grants_and_the_empty_prefix() {
        let cli = parse(&[
            "member", "add", "bob", "--write", "", "--write", "src", "--read", "docs",
        ])
        .unwrap();
        let Command::Member {
            command: MemberCommand::Add { read, write, .. },
        } = cli.command
        else {
            panic!("not member add");
        };
        assert_eq!(write, ["", "src"]);
        assert_eq!(read, ["docs"]);
    }

    #[test]
    fn takes_run_as_a_flag_for_the_whole_repository() {
        let cli = parse(&["member", "add", "bob", "--run"]).unwrap();
        let Command::Member {
            command: MemberCommand::Add { run, .. },
        } = cli.command
        else {
            panic!("not member add");
        };
        assert!(run);
        assert!(parse(&["member", "add", "bob", "--run", "src"]).is_err());
    }

    #[test]
    fn takes_the_image_grants_as_flags_for_the_whole_repository() {
        let cli = parse(&["member", "add", "bob", "--image-pull", "--image-push"]).unwrap();
        let Command::Member {
            command:
                MemberCommand::Add {
                    image_pull,
                    image_push,
                    run,
                    ..
                },
        } = cli.command
        else {
            panic!("not member add");
        };
        assert!(image_pull && image_push && !run);
        assert!(parse(&["member", "add", "bob", "--image-pull", "src"]).is_err());
    }

    #[test]
    fn takes_the_release_grant_as_a_flag_for_the_whole_repository() {
        let cli = parse(&["member", "add", "bob", "--release"]).unwrap();
        let Command::Member {
            command: MemberCommand::Add { release, run, .. },
        } = cli.command
        else {
            panic!("not member add");
        };
        assert!(release && !run);
        assert!(parse(&["member", "add", "bob", "--release", "src"]).is_err());
    }

    #[test]
    fn takes_the_propose_grant_as_a_flag_for_the_whole_repository() {
        let cli = parse(&["member", "add", "bob", "--propose"]).unwrap();
        let Command::Member {
            command: MemberCommand::Add {
                propose, release, ..
            },
        } = cli.command
        else {
            panic!("not member add");
        };
        assert!(propose && !release);
        assert!(parse(&["member", "add", "bob", "--propose", "src"]).is_err());
    }

    #[test]
    fn takes_repeated_labels_and_one_repository_to_register_a_runner() {
        let cli = parse(&[
            "runner",
            "register",
            "0195f0d0-0000-7000-8000-000000000001",
            "--label",
            "a",
            "--label",
            "b",
            "--repo",
            "app",
        ])
        .unwrap();
        let Command::Runner {
            command: RunnerCommand::Register {
                labels, repository, ..
            },
        } = cli.command
        else {
            panic!("not runner register");
        };
        assert_eq!(labels, ["a", "b"]);
        assert_eq!(repository.as_deref(), Some("app"));
        assert!(parse(&["runner", "register"]).is_err());
    }

    #[test]
    fn takes_a_timeout_only_with_wait_and_defaults_it_to_600_seconds() {
        let Command::Checks(checks) = parse(&["checks", "--wait"]).unwrap().command else {
            panic!("not checks");
        };
        assert_eq!((checks.timeout, checks.poll_interval_ms), (600, 2000));
        assert!(parse(&["checks", "--timeout", "5"]).is_err());
        assert!(parse(&["checks", "abc", "--wait", "--timeout", "5"]).is_ok());
    }

    #[test]
    fn takes_plan_as_a_verb_of_checks_and_a_changeset_otherwise() {
        let Command::Checks(checks) = parse(&["checks", "plan"]).unwrap().command else {
            panic!("not checks");
        };
        let Some(ChecksCommand::Plan { draft }) = checks.command else {
            panic!("not plan");
        };
        assert_eq!(draft, "default");
        assert!(parse(&["checks", "plan", "--draft", "work"]).is_ok());
        assert!(parse(&["checks", "plan", "--wait"]).is_err());
        assert!(parse(&["checks", "abc"]).is_ok());
    }

    #[test]
    fn takes_the_words_after_the_separator_as_the_command_of_a_run() {
        let Command::Run(run) = parse(&[
            "run", "--add", "a", "--add", "b", "--output", "out", "--", "make", "-j", "4",
        ])
        .unwrap()
        .command
        else {
            panic!("not run");
        };
        assert_eq!(run.command, ["make", "-j", "4"]);
        assert_eq!(
            (run.add, run.outputs),
            (vec!["a".into(), "b".into()], vec!["out".into()])
        );
        assert!(run.draft.is_none() && run.prefix.is_none());
        assert!(parse(&["run"]).is_err());
        assert!(parse(&["run", "--add", "a"]).is_err());
    }

    #[test]
    fn takes_a_run_or_a_draft_to_fetch_from_and_not_both() {
        assert!(parse(&["fetch", "out/a"]).is_ok());
        assert!(parse(&["fetch", "out/a", "dest", "--run", "3"]).is_ok());
        assert!(parse(&["fetch", "out/a", "--draft", "work"]).is_ok());
        assert!(parse(&["fetch", "out/a", "--draft", "work", "--run", "3"]).is_err());
    }

    #[test]
    fn requires_the_issuer_to_log_in() {
        assert!(parse(&["login", "http://s"]).is_err());
        assert!(parse(&["login", "http://s", "--issuer", "http://i"]).is_ok());
    }

    #[test]
    fn rejects_a_repository_that_is_not_org_slash_repo() {
        assert!(parse(&["use", "acme"]).is_err());
        assert!(parse(&["use", "acme/app"]).is_ok());
    }
}
