//! What each verb does: reads the local state, calls the API and prints the result.

use std::io::Write;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use object_cache::Address;
use reqwest::Client;
use serde::Serialize;

use crate::api::Api;
use crate::cache::Cache;
use crate::cli::{
    Checks, ChecksCommand, Cli, Command, Credentials, Discard, Land, Login, MemberCommand,
    OrgCommand, PoolArguments, PoolCommand, Put, RepoCommand, Role as CliRole, RunnerCommand,
};
use crate::content::{Remote, Store, identify_file, receive};
use crate::failure::Failure;
use crate::login::{self, RenewalError};
use crate::state::{RepositoryRef, State, StateFile};
use crate::view::View;
use crate::wire::{
    Access, Blame, Check, Grant, Kind, Member, NewPool, NewRunner, Plan, PlanOutcome, PlanReason,
    PoolRules, ReasonKind, Revert, Role, Runner, StagedFile,
};

mod edit;
mod find;
mod release;
mod run;
mod workspace;

/// What the verbs run against: the HTTP client, the local state and the object cache.
pub struct Context {
    /// The client for the server, the issuer and the object store.
    pub http: Client,
    /// The state file.
    pub state: StateFile,
    /// The objects kept between invocations.
    pub cache: Cache,
    /// The token source, server and exchange the command line or the environment gave.
    pub credentials: Credentials,
}

/// Runs the verb of `cli`. `err` is where a prompt goes, `out` where the result does.
///
/// # Errors
///
/// Fails with what the verb could not do; [`Failure::exit_code`] says how.
pub async fn execute(
    cli: Cli,
    context: &Context,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<(), Failure> {
    let json = cli.json;
    match cli.command {
        Command::Login(arguments) => log_in(context, &arguments, json, out, err).await,
        Command::Use { repository } => select(context, repository).await,
        Command::Put(arguments) => put(context, &arguments).await,
        Command::Land(arguments) => land(context, &arguments, json, out).await,
        Command::Discard(arguments) => discard(context, &arguments).await,
        Command::Find(arguments) => find::find(context, &arguments, json, out).await,
        Command::Edit(arguments) => edit::edit(context, &arguments, json, out).await,
        Command::Open(arguments) => workspace::open(context, &arguments).await,
        Command::Status => workspace::status(context, json, out).await,
        Command::Diff { path } => workspace::diff(context, path.as_deref(), json, out).await,
        Command::Describe { message } => workspace::describe(context, &message).await,
        Command::Restore { path } => workspace::restore(context, &path).await,
        Command::Log { path, first_parent } => log(context, &path, first_parent, json, out).await,
        Command::Blame { path, at } => blame(context, &path, at, json, out).await,
        Command::Read { path } => read(context, &path, json, out).await,
        Command::Org {
            command: OrgCommand::Create { organisation },
        } => create_organisation(context, &organisation, json, out).await,
        Command::Org {
            command: OrgCommand::Delete { organisation },
        } => delete_organisation(context, &organisation, json, out).await,
        Command::Org {
            command: OrgCommand::Undelete { organisation },
        } => undelete_organisation(context, &organisation, json, out).await,
        Command::Repo {
            command: RepoCommand::Create { repository },
        } => create_repository(context, &repository, json, out).await,
        Command::Repo {
            command: RepoCommand::List { organisation },
        } => list_repositories(context, &organisation, json, out).await,
        Command::Repo {
            command: RepoCommand::Show { repository },
        } => show_repository(context, &repository, json, out).await,
        Command::Repo {
            command: RepoCommand::Delete { repository },
        } => delete_repository(context, &repository, json, out).await,
        Command::Repo {
            command: RepoCommand::Undelete { repository },
        } => undelete_repository(context, &repository, json, out).await,
        Command::Member { command } => member(context, command).await,
        Command::Runner { command } => runner(context, command, json, out).await,
        Command::Pool { command } => pool(context, command, json, out).await,
        Command::Run(arguments) => run::run(context, &arguments, json, out, err).await,
        Command::Fetch(arguments) => run::fetch(context, &arguments).await,
        Command::Checks(arguments) => checks(context, &arguments, json, out).await,
        Command::Release(arguments) => release::release(context, &arguments, json, out).await,
        Command::Refs => release::refs(context, json, out).await,
    }
}

/// The server to call, the token to call it with and the repository selected.
struct Session {
    server: String,
    token: String,
    repository: Option<RepositoryRef>,
}

impl Session {
    /// The session of the stored login, or of the token source: the token is read, and exchanged
    /// where an exchange is configured, and the server is the one given or else the stored one.
    async fn open(context: &Context) -> Result<Self, Failure> {
        let credentials = &context.credentials;
        let given = credentials.server_url.as_deref().map(trim_server);
        let Some(source) = credentials.source() else {
            let mut state = context.state.require()?;
            if state
                .refresh
                .as_ref()
                .is_some_and(|kept| kept.is_due(login::now()))
            {
                state = renewed(context, state).await?;
            }
            let token = state.token.ok_or_else(not_logged_in)?;
            return Ok(Self {
                server: given.unwrap_or(state.server),
                token,
                repository: state.repository,
            });
        };
        let mut token = source.read()?;
        if let Some(exchange) = credentials.exchange() {
            token = exchange.exchange(&context.http, &token).await?;
        }
        let stored = context.state.load()?;
        let server = match (given, &stored) {
            (Some(server), _) => server,
            (None, Some(state)) => state.server.clone(),
            (None, None) => return Err(no_server()),
        };
        Ok(Self {
            server,
            token,
            repository: stored.and_then(|state| state.repository),
        })
    }

    fn api<'a>(&'a self, context: &'a Context) -> Api<'a> {
        Api::new(&context.http, &self.server, &self.token)
    }

    fn repository(&self) -> Result<&RepositoryRef, Failure> {
        self.repository.as_ref().ok_or_else(|| {
            Failure::Other("no repository selected; run `ch use <org>/<repo>`".to_owned())
        })
    }
}

/// `state`, whose token is due, with a renewed token; as it is, saying why on standard error, where
/// the token could not be renewed and has not expired yet.
async fn renewed(context: &Context, state: State) -> Result<State, Failure> {
    let is_expired = state
        .refresh
        .as_ref()
        .is_none_or(|kept| kept.expires_at <= login::now());
    match renew(context).await {
        Ok(renewed) => Ok(renewed),
        Err(failure @ Failure::NotLoggedIn(_)) => Err(failure),
        Err(failure) if !is_expired => {
            eprintln!("ch: {failure}; the token is used until it expires");
            Ok(state)
        }
        Err(failure) => Err(failure),
    }
}

/// Renews the stored token while no other `ch` does, unless one did while this waited: the state
/// as it is then stored. A login the issuer refuses to renew is forgotten.
async fn renew(context: &Context) -> Result<State, Failure> {
    let lock = context.state.lock().await?;
    let mut state = context.state.require()?;
    let Some(kept) = state.refresh.take_if(|kept| kept.is_due(login::now())) else {
        return Ok(state);
    };
    match login::renew(&context.http, &kept).await {
        Ok(tokens) => {
            state.token = Some(tokens.access_token);
            state.refresh = tokens.refresh;
            lock.save(&state)?;
            Ok(state)
        }
        Err(RenewalError::Refused) => {
            state.token = None;
            lock.save(&state)?;
            Err(Failure::NotLoggedIn(
                "the login is over: the issuer refused to renew it; run `ch login`".to_owned(),
            ))
        }
        Err(RenewalError::Failed(reason)) => {
            Err(Failure::Other(format!("cannot renew the login: {reason}")))
        }
    }
}

fn not_logged_in() -> Failure {
    Failure::NotLoggedIn("not logged in; run `ch login`".to_owned())
}

fn no_server() -> Failure {
    Failure::NotLoggedIn("no server; pass --server, set CH_SERVER or run `ch use`".to_owned())
}

fn trim_server(server: &str) -> String {
    server.trim_end_matches('/').to_owned()
}

fn print_json(out: &mut impl Write, value: &impl Serialize) -> Result<(), Failure> {
    let text = serde_json::to_string(value)
        .map_err(|error| Failure::Other(format!("cannot print JSON: {error}")))?;
    writeln!(out, "{text}")?;
    Ok(())
}

async fn log_in(
    context: &Context,
    arguments: &Login,
    json: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<(), Failure> {
    if context.credentials.source().is_some() {
        return Err(Failure::Other(
            "login is not used with a token source; drop --token-file and --token-env".to_owned(),
        ));
    }
    let flow = login::start(&context.http, &arguments.issuer, &arguments.client_id).await?;
    writeln!(err, "{}", flow.prompt())?;
    let tokens = flow.poll(&context.http).await?;
    let server = trim_server(&arguments.server);
    // Asked before the state is saved, so that a login that names no one stores nothing.
    let principal = Api::new(&context.http, &server, &tokens.access_token)
        .principal()
        .await?;
    let lock = context.state.lock().await?;
    let repository = context
        .state
        .load()
        .ok()
        .flatten()
        .filter(|state| state.server == server)
        .and_then(|state| state.repository);
    lock.save(&State {
        server,
        token: Some(tokens.access_token),
        refresh: tokens.refresh,
        repository,
    })?;
    drop(lock);
    if json {
        print_json(out, &principal)
    } else {
        match &principal.actor {
            None => writeln!(
                out,
                "logged in as {} at {}, principal {}",
                principal.subject, principal.issuer, principal.id
            )?,
            Some(actor) => writeln!(
                out,
                "logged in as the bot {} of {} at {}, principal {}",
                actor.subject, principal.subject, principal.issuer, principal.id
            )?,
        }
        Ok(())
    }
}

/// Records `repository`. Without a state, a token source and `--server` give it a state of its
/// own, which holds no token.
async fn select(context: &Context, repository: RepositoryRef) -> Result<(), Failure> {
    let credentials = &context.credentials;
    let lock = context.state.lock().await?;
    let mut state = match (
        context.state.load()?,
        credentials.source(),
        &credentials.server_url,
    ) {
        (Some(state), _, _) => state,
        (None, Some(_), Some(server)) => State {
            server: trim_server(server),
            token: None,
            refresh: None,
            repository: None,
        },
        (None, Some(_), None) => return Err(no_server()),
        (None, None, _) => return Err(not_logged_in()),
    };
    state.repository = Some(repository);
    lock.save(&state)
}

/// The address of `bytes`: `sha256:` and the digest in lowercase hex.
pub(crate) fn address(bytes: &[u8]) -> String {
    Address::of(bytes).to_string()
}

/// The address a SHA-256 `digest` makes.
pub(crate) fn digest_address(digest: [u8; 32]) -> String {
    Address::new(digest).to_string()
}

async fn put(context: &Context, arguments: &Put) -> Result<(), Failure> {
    if let Some(view) = View::find(&std::env::current_dir()?)? {
        return Err(Failure::Usage(format!(
            "put is for a caller without a view, and this is inside the view at {}; edit its files and run `ch status`, `ch describe` and `ch land`",
            view.root.display()
        )));
    }
    let session = Session::open(context).await?;
    let repository = session.repository()?;
    let api = session.api(context);
    match (arguments.delete, &arguments.file) {
        (false, Some(file)) => {
            let identity = identify_file(file)?;
            let mut store = Store::new(context, &api, repository, &arguments.draft);
            store.add_file(&arguments.path, file, &identity)?;
            store.send().await?;
            let staged = StagedFile {
                kind: if arguments.executable {
                    Kind::Executable
                } else {
                    Kind::Regular
                },
                chunked: identity.chunked(),
                content: identity.content,
                preconditions: Vec::new(),
            };
            api.stage(repository, &arguments.draft, &arguments.path, &staged)
                .await
        }
        (true, None) => {
            api.stage_deletion(repository, &arguments.draft, &arguments.path)
                .await
        }
        (true, Some(_)) | (false, None) => Err(Failure::Other(
            "put takes a file, or --delete and no file".to_owned(),
        )),
    }
}

async fn land(
    context: &Context,
    arguments: &Land,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    if let Some(view) = View::find(&std::env::current_dir()?)? {
        return workspace::land(context, view, arguments.message.as_deref(), json, out).await;
    }
    let message = arguments
        .message
        .as_deref()
        .ok_or_else(|| Failure::Usage("land needs --message outside a view".to_owned()))?;
    let session = Session::open(context).await?;
    let api = session.api(context);
    let repository = session.repository()?;
    let landed = api.land(repository, &arguments.draft, message).await?;
    workspace::tell_left_open(&api, repository, &arguments.draft, None).await;
    if json {
        print_json(out, &landed)
    } else {
        writeln!(out, "{}", landed.changeset)?;
        Ok(())
    }
}

async fn discard(context: &Context, arguments: &Discard) -> Result<(), Failure> {
    if let Some(view) = View::find(&std::env::current_dir()?)? {
        return workspace::discard(context, view).await;
    }
    let session = Session::open(context).await?;
    let api = session.api(context);
    let repository = session.repository()?;
    let workspace = api.workspace(repository, &arguments.draft).await?;
    api.discard(repository, &arguments.draft, workspace.version)
        .await
}

async fn log(
    context: &Context,
    path: &str,
    first_parent: bool,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let session = Session::open(context).await?;
    let history = session
        .api(context)
        .history(session.repository()?, path, first_parent)
        .await?;
    if json {
        return print_json(out, &history.versions);
    }
    for version in &history.versions {
        let subject = version.message.lines().next().unwrap_or_default();
        writeln!(out, "{} {} {subject}", version.changeset, version.content)?;
    }
    Ok(())
}

/// Prints one line per line of the file: its number, and the changeset, timestamp and author that
/// introduced it. A file that is not text prints that it is binary.
async fn blame(
    context: &Context,
    path: &str,
    at: Option<String>,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let session = Session::open(context).await?;
    let api = session.api(context);
    let repository = session.repository()?;
    let at = match at {
        Some(at) => at,
        None => api.reference(repository, "main").await?.changeset,
    };
    let blame = api.blame(repository, &at, path).await?;
    if json {
        return print_json(out, &blame);
    }
    match blame {
        Blame::Lines { lines } => {
            for (number, line) in (1_u64..).zip(&lines) {
                writeln!(
                    out,
                    "{number} {} {} {}",
                    line.changeset, line.timestamp, line.author
                )?;
            }
        }
        Blame::Binary => writeln!(out, "{path}: binary file")?,
    }
    Ok(())
}

/// `read --json`: the file's path and kind, and its bytes as text where they are UTF-8 and as
/// base64 where they are not.
#[derive(Serialize)]
struct ReadOutput<'a> {
    path: &'a str,
    kind: Kind,
    #[serde(flatten)]
    content: Content,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Content {
    Content(String),
    ContentBase64(String),
}

async fn read(
    context: &Context,
    path: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let session = Session::open(context).await?;
    let file = session
        .api(context)
        .file(session.repository()?, path)
        .await?;
    let remote = Remote {
        download: &file.download,
        content: None,
        chunked: file.chunked,
        chunks: &file.chunks,
    };
    if !json {
        receive(&context.http, &context.cache, remote, out).await?;
        return Ok(());
    }
    let mut bytes = Vec::new();
    receive(&context.http, &context.cache, remote, &mut bytes).await?;
    let content = match String::from_utf8(bytes) {
        Ok(text) => Content::Content(text),
        Err(error) => Content::ContentBase64(STANDARD.encode(error.into_bytes())),
    };
    print_json(
        out,
        &ReadOutput {
            path,
            kind: file.kind,
            content,
        },
    )
}

async fn create_organisation(
    context: &Context,
    organisation: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let session = Session::open(context).await?;
    let created = session
        .api(context)
        .create_organisation(organisation)
        .await?;
    if json {
        print_json(out, &created)
    } else {
        writeln!(out, "created organisation {}", created.name)?;
        Ok(())
    }
}

async fn create_repository(
    context: &Context,
    repository: &RepositoryRef,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let session = Session::open(context).await?;
    let created = session.api(context).create_repository(repository).await?;
    if json {
        print_json(out, &created)
    } else {
        writeln!(
            out,
            "created repository {}/{}, id {}",
            repository.organisation, created.name, created.id
        )?;
        Ok(())
    }
}

/// Prints every repository of `organisation` the caller may read, reading the listing a page at a
/// time until it has no next page.
async fn list_repositories(
    context: &Context,
    organisation: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let session = Session::open(context).await?;
    let api = session.api(context);
    let mut repositories = Vec::new();
    let mut cursor = None;
    loop {
        let page = api.repositories(organisation, cursor.as_deref()).await?;
        repositories.extend(page.repos);
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    if json {
        return print_json(out, &repositories);
    }
    for repository in &repositories {
        let public = match repository.public {
            Some(true) => "public",
            Some(false) => "private",
            None => "-",
        };
        let main = repository.main.as_deref().unwrap_or("-");
        writeln!(
            out,
            "{organisation}/{} {} {public} {main}",
            repository.name, repository.id
        )?;
    }
    Ok(())
}

async fn show_repository(
    context: &Context,
    repository: &RepositoryRef,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let session = Session::open(context).await?;
    let found = session.api(context).repository(repository).await?;
    if json {
        print_json(out, &found)
    } else {
        writeln!(
            out,
            "repository {}/{}, id {}",
            repository.organisation, found.name, found.id
        )?;
        Ok(())
    }
}

async fn delete_organisation(
    context: &Context,
    organisation: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let session = Session::open(context).await?;
    let deleted = session
        .api(context)
        .delete_organisation(organisation)
        .await?;
    if json {
        print_json(out, &deleted)
    } else {
        writeln!(
            out,
            "deleted organisation {organisation}; purge due {}",
            deleted.purge_at
        )?;
        Ok(())
    }
}

async fn undelete_organisation(
    context: &Context,
    organisation: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let session = Session::open(context).await?;
    let undeleted = session
        .api(context)
        .undelete_organisation(organisation)
        .await?;
    if json {
        print_json(out, &undeleted)
    } else {
        writeln!(out, "undeleted organisation {}", undeleted.name)?;
        Ok(())
    }
}

async fn delete_repository(
    context: &Context,
    repository: &RepositoryRef,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let session = Session::open(context).await?;
    let deleted = session.api(context).delete_repository(repository).await?;
    if json {
        print_json(out, &deleted)
    } else {
        writeln!(
            out,
            "deleted repository {}/{}; purge due {}",
            repository.organisation, repository.repository, deleted.purge_at
        )?;
        Ok(())
    }
}

async fn undelete_repository(
    context: &Context,
    repository: &RepositoryRef,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let session = Session::open(context).await?;
    let undeleted = session.api(context).undelete_repository(repository).await?;
    if json {
        print_json(out, &undeleted)
    } else {
        writeln!(
            out,
            "undeleted repository {}/{}, id {}",
            repository.organisation, undeleted.name, undeleted.id
        )?;
        Ok(())
    }
}

/// The grants the `--read` and `--write` prefixes name, and one on the whole repository for each
/// access of `whole`.
fn grants(principal: &str, read: Vec<String>, write: Vec<String>, whole: &[Access]) -> Vec<Grant> {
    let named = |prefixes: Vec<String>, access: Access| {
        prefixes.into_iter().map(move |prefix| Grant {
            principal: principal.to_owned(),
            prefix,
            access,
        })
    };
    named(read, Access::Read)
        .chain(named(write, Access::Write))
        .chain(
            whole
                .iter()
                .flat_map(|access| named(vec![String::new()], *access)),
        )
        .collect()
}

async fn member(context: &Context, command: MemberCommand) -> Result<(), Failure> {
    let session = Session::open(context).await?;
    let repository = session.repository()?;
    let api = session.api(context);
    match command {
        MemberCommand::Add {
            principal,
            role,
            read,
            write,
            run,
            image_pull,
            image_push,
            release,
            propose,
            secrets,
        } => {
            let member = Member {
                principal: principal.clone(),
                role: match role {
                    CliRole::Admin => Role::Admin,
                    CliRole::Member => Role::Member,
                },
            };
            api.put_member(&repository.organisation, &member).await?;
            let whole: Vec<Access> = [
                (run, Access::Run),
                (image_pull, Access::ImagePull),
                (image_push, Access::ImagePush),
                (release, Access::Release),
                (propose, Access::Propose),
                (secrets, Access::Secrets),
            ]
            .into_iter()
            .filter_map(|(held, access)| held.then_some(access))
            .collect();
            for grant in grants(&principal, read, write, &whole) {
                api.change_grant(repository, &grant, true).await?;
            }
            Ok(())
        }
        MemberCommand::Remove {
            principal,
            read,
            write,
        } => {
            if read.is_empty() && write.is_empty() {
                return api
                    .delete_member(&repository.organisation, &principal)
                    .await;
            }
            for grant in grants(&principal, read, write, &[]) {
                api.change_grant(repository, &grant, false).await?;
            }
            Ok(())
        }
    }
}

/// The scope of a registration as `runner list` prints it.
fn scope(runner: &Runner) -> String {
    format!("pool:{}", runner.pool)
}

fn pool_rules(arguments: PoolArguments) -> PoolRules {
    PoolRules {
        repositories: (!arguments.repositories.is_empty()).then_some(arguments.repositories),
        kinds: arguments.kinds,
        least_isolation: arguments.isolation,
    }
}

async fn pool(
    context: &Context,
    command: PoolCommand,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let session = Session::open(context).await?;
    let organisation = &session.repository()?.organisation;
    let api = session.api(context);
    let changed = match command {
        PoolCommand::Create { name, rules } => {
            let new = NewPool {
                name,
                rules: pool_rules(rules),
            };
            api.create_pool(organisation, &new).await?
        }
        PoolCommand::Change { name, rules } => {
            api.change_pool(organisation, &name, &pool_rules(rules))
                .await?
        }
        PoolCommand::List => {
            let pools = api.pools(organisation).await?.pools;
            if json {
                return print_json(out, &pools);
            }
            for pool in &pools {
                let repositories = pool.repository_ids.as_ref().map_or_else(
                    || "all".to_owned(),
                    |ids| {
                        ids.iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(",")
                    },
                );
                writeln!(
                    out,
                    "{} {} {} {repositories}",
                    pool.name, pool.kinds, pool.least_isolation
                )?;
            }
            return Ok(());
        }
        PoolCommand::Remove { name } => return api.remove_pool(organisation, &name).await,
    };
    if json {
        print_json(out, &changed)
    } else {
        writeln!(out, "{}", changed.name)?;
        Ok(())
    }
}

async fn runner(
    context: &Context,
    command: RunnerCommand,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let session = Session::open(context).await?;
    let organisation = &session.repository()?.organisation;
    let api = session.api(context);
    match command {
        RunnerCommand::Register {
            principal,
            spiffe_id,
            labels,
            repository,
            pool,
        } => {
            let new = NewRunner {
                principal,
                spiffe_id,
                labels,
                repository,
                pool,
            };
            let runner = api.register_runner(organisation, &new).await?;
            if json {
                print_json(out, &runner)
            } else {
                writeln!(out, "{}", runner.id)?;
                Ok(())
            }
        }
        RunnerCommand::List => {
            let runners = api.runners(organisation).await?.runners;
            if json {
                return print_json(out, &runners);
            }
            for runner in &runners {
                let labels = if runner.labels.is_empty() {
                    "-".to_owned()
                } else {
                    runner.labels.join(",")
                };
                writeln!(
                    out,
                    "{} {} {} {labels}",
                    runner.id,
                    scope(runner),
                    runner.principal
                )?;
            }
            Ok(())
        }
        RunnerCommand::Remove { id } => api.remove_runner(organisation, id).await,
    }
}

/// `checks --json`: `last-green`, whether the checks of the changeset are queued, and the checks.
#[derive(Serialize)]
struct ChecksOutput<'a> {
    last_green: Option<&'a str>,
    planned: bool,
    checks: &'a [Check],
}

/// The revert lines of `checks`: each revert changeset, each conflicting path and each failure once.
fn reverts(checks: &[Check]) -> Vec<String> {
    let mut lines = Vec::new();
    for revert in checks.iter().filter_map(|check| check.revert.as_ref()) {
        let found = match revert {
            Revert::Landed { changeset } => vec![format!("revert {changeset}")],
            Revert::Conflicted { paths } => paths
                .iter()
                .map(|path| format!("conflict {path}"))
                .collect(),
            Revert::Failed { reason } => vec![format!("revert failed: {reason}")],
        };
        for line in found {
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
    }
    lines
}

fn print_checks(
    out: &mut impl Write,
    last_green: Option<&str>,
    planned: bool,
    checks: &[Check],
) -> Result<(), Failure> {
    writeln!(out, "last-green {}", last_green.unwrap_or("none"))?;
    if !planned {
        writeln!(out, "not yet planned")?;
    }
    for check in checks {
        let blocking = if check.blocking {
            "blocking"
        } else {
            "non-blocking"
        };
        let exit = check
            .exit_code
            .map_or_else(|| "-".to_owned(), |code| code.to_string());
        writeln!(
            out,
            "{} {blocking} {} {exit}",
            check.name,
            check.state.label()
        )?;
    }
    for line in reverts(checks) {
        writeln!(out, "{line}")?;
    }
    Ok(())
}

/// The names of `checks` for which `selected` holds, as one text.
fn names(checks: &[Check], selected: impl Fn(&Check) -> bool) -> String {
    let names: Vec<&str> = checks
        .iter()
        .filter(|check| selected(check))
        .map(|check| check.name.as_str())
        .collect();
    names.join(", ")
}

/// `checks plan`: in a view, the view's draft after its edits are sent; elsewhere `draft`.
async fn plan(
    context: &Context,
    draft: &str,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let plan = if let Some(view) = View::find(&std::env::current_dir()?)? {
        workspace::plan(context, view).await?
    } else {
        let session = Session::open(context).await?;
        session
            .api(context)
            .plan(session.repository()?, draft)
            .await?
    };
    if json {
        print_json(out, &plan)
    } else {
        print_plan(out, &plan)
    }
}

/// One line per check, then its inputs on a line of their own.
fn print_plan(out: &mut impl Write, plan: &Plan) -> Result<(), Failure> {
    for check in &plan.checks {
        let blocking = if check.blocking {
            "blocking"
        } else {
            "non-blocking"
        };
        let outcome = match check.outcome {
            PlanOutcome::Cached => "cached".to_owned(),
            PlanOutcome::Run => {
                let reasons: Vec<String> = check.reasons.iter().map(reason).collect();
                format!("run ({})", reasons.join("; "))
            }
        };
        writeln!(out, "{} {blocking} {outcome}", check.name)?;
        writeln!(out, "  inputs: {}", check.inputs.join(", "))?;
    }
    Ok(())
}

fn reason(reason: &PlanReason) -> String {
    match reason.reason {
        ReasonKind::InputsChanged => "inputs changed".to_owned(),
        ReasonKind::NeedRuns => format!("needs {} to run", reason.check.as_deref().unwrap_or("?")),
        ReasonKind::NoPassedRun => "no passed run".to_owned(),
    }
}

async fn checks(
    context: &Context,
    arguments: &Checks,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    if let Some(ChecksCommand::Plan { draft }) = &arguments.command {
        return plan(context, draft, json, out).await;
    }
    let session = Session::open(context).await?;
    let repository = session.repository()?;
    let api = session.api(context);
    let changeset = match &arguments.changeset {
        Some(changeset) => changeset.clone(),
        None => api.reference(repository, "main").await?.changeset,
    };
    let started = Instant::now();
    let timeout = Duration::from_secs(arguments.timeout);
    let interval = Duration::from_millis(arguments.poll_interval_ms);
    let (planned, checks, timed_out) = loop {
        let listed = api.checks(repository, &changeset).await?;
        let (planned, checks) = (listed.planned, listed.checks);
        // Until the checks are planned the list is not all of them, however they stand.
        if !arguments.wait || (planned && checks.iter().all(|check| check.state.ended())) {
            break (planned, checks, false);
        }
        let left = timeout.saturating_sub(started.elapsed());
        if left.is_zero() {
            break (planned, checks, true);
        }
        tokio::time::sleep(interval.min(left)).await;
    };
    // The checks listing has answered for the repository, so a ref not set is `last-green` not
    // yet moved.
    let last_green = match api.reference(repository, "last-green").await {
        Ok(reference) => Some(reference.changeset),
        Err(Failure::Denied(_)) => None,
        Err(failure) => return Err(failure),
    };
    if json {
        print_json(
            out,
            &ChecksOutput {
                last_green: last_green.as_deref(),
                planned,
                checks: &checks,
            },
        )?;
    } else {
        print_checks(out, last_green.as_deref(), planned, &checks)?;
    }
    if timed_out && !planned {
        return Err(Failure::ChecksNotPassed(format!(
            "timed out after {} seconds; ended before the checks were planned",
            arguments.timeout
        )));
    }
    if timed_out {
        let running = names(&checks, |check| !check.state.ended());
        return Err(Failure::ChecksNotPassed(format!(
            "timed out after {} seconds; not ended: {running}",
            arguments.timeout
        )));
    }
    let failed = names(&checks, |check| check.blocking && !check.state.passed());
    if arguments.wait && !failed.is_empty() {
        return Err(Failure::ChecksNotPassed(format!(
            "blocking checks did not pass: {failed}"
        )));
    }
    Ok(())
}
