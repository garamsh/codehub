//! The scenarios: what each sets up, and what each agent does until the run is over, or, in
//! `landing-rate`, which landings start when.

use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use clap::ValueEnum;
use reqwest::Method;
use serde_json::json;
use tokio::task::JoinSet;

use crate::Failure;
use crate::api::{Api, Session};
use crate::cpu::{PostgresCpu, Sampler};
use crate::logs::{Sink, Tally};
use crate::proxy::{Proxy, Relay};
use crate::services::{self, Bucket, Database, Replica};
use crate::stats::{
    EndToEnd, ExternalCalls, Kind, Rate, Recorder, Report, RoundTrips, ratio, succeeded,
};
use crate::tokens::Tokens;

/// How many `codehub` processes a scenario starts; agents are spread over them round robin.
const REPLICAS: usize = 2;

/// The organisation and repository every agent works in.
const ORGANISATION: &str = "acme";
const REPOSITORY: &str = "app";

/// How many times a landing is attempted before it is given up on as stuck; a run by duration
/// stops a landing at the deadline long before.
const ATTEMPTS: u64 = 1000;

/// Lines of the shared file each agent of `same-file` owns.
const OWNED_LINES: usize = 3;

/// Files `read-heavy` seeds and reads.
const SEEDED_FILES: u64 = 20;

/// How often the replicas are checked for being alive.
const WATCH: Duration = Duration::from_millis(250);

/// Files `landing-rate` lands in each draft of the seed.
const SEED_BATCH: u64 = 1000;

/// Drafts of the seed staged at once.
const SEED_DRAFTS: usize = 16;

/// Land requests `landing-rate` makes one at a time, before each measurement, to count their round
/// trips.
const PROBES: u64 = 10;

/// How often the tokens are fetched again: Keycloak's last five minutes, and a seed of a million
/// files takes hours.
const TOKEN_REFRESH: Duration = Duration::from_secs(60);

/// A kind of load.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Scenario {
    /// Each agent lands a file of its own.
    Disjoint,
    /// Each agent edits its own lines of one shared file.
    SameFile,
    /// About nine operations in ten read a file or its history, the rest land.
    ReadHeavy,
    /// Introspection identity and AuthZEN authorisation, many paths per landing.
    External,
    /// Landings start at a set rate however long each takes, each changing files of a repository
    /// seeded with a set number, with the database reached through a relay that delays it.
    LandingRate,
}

impl Scenario {
    /// The scenarios of agents, in the order `all` runs them.
    pub const ALL: [Self; 4] = [
        Self::Disjoint,
        Self::SameFile,
        Self::ReadHeavy,
        Self::External,
    ];

    /// The name the table prints and the command line takes.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Disjoint => "disjoint",
            Self::SameFile => "same-file",
            Self::ReadHeavy => "read-heavy",
            Self::External => "external",
            Self::LandingRate => "landing-rate",
        }
    }
}

/// When an agent stops.
#[derive(Clone, Copy)]
pub enum Limit {
    /// After this long.
    Duration(Duration),
    /// After this many operations.
    Operations(u64),
}

/// The parameters of a run.
#[derive(Clone, Copy)]
pub struct Plan {
    /// Concurrent agents.
    pub agents: usize,
    /// When each stops.
    pub limit: Limit,
    /// Files per landing of `external` and `landing-rate`.
    pub paths_per_landing: usize,
    /// Files `landing-rate` seeds the repository with.
    pub files: u64,
}

/// The server the scenarios start.
#[derive(Clone, Copy)]
pub struct Server<'a> {
    /// The built `codehub`.
    pub binary: &'a Path,
    /// Where the replicas' logs and metrics go; none are kept without it.
    pub logs: Option<&'a Path>,
}

/// One measurement of `landing-rate`.
#[derive(Clone, Copy)]
pub struct Pace {
    /// Landings started a second.
    pub rate: f64,
    /// What is added to each round trip to the database.
    pub database_delay: Duration,
}

/// How one operation ended.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// It did what it set out to.
    Done,
    /// The run's time was up while a landing was still losing the compare-and-swap; it is not
    /// counted as an operation, and is not a failure.
    Cut,
    /// A status the scenario does not expect.
    Failed,
}

impl Outcome {
    fn of(status: u16) -> Self {
        if succeeded(status) {
            Self::Done
        } else {
            Self::Failed
        }
    }
}

/// What a landing stages.
#[derive(Clone, Copy)]
enum Work {
    /// One file of the agent's own.
    Own,
    /// The agent's lines of the shared file.
    Shared,
    /// Many files under `docs/`.
    Many,
    /// Files of the seeded repository, chosen by the operation.
    Seeded,
}

struct Context {
    api: Api,
    scenario: Scenario,
    plan: Plan,
    bases: Vec<String>,
    /// Replaced by `refresh_tokens` while the run lasts.
    tokens: RwLock<Vec<String>>,
    /// Set once, when the measured period starts; never in `landing-rate`, whose landings run to
    /// their end.
    deadline: OnceLock<Instant>,
}

impl Context {
    fn session(&self, agent: usize) -> Session<'_> {
        let token = pick(
            &self.tokens.read().unwrap_or_else(PoisonError::into_inner),
            agent,
        )
        .to_owned();
        self.api
            .session(pick(&self.bases, agent), token, ORGANISATION, REPOSITORY)
    }

    fn past_deadline(&self) -> bool {
        self.deadline
            .get()
            .is_some_and(|end| Instant::now() >= *end)
    }

    /// Whether a landing whose first land request was made at `began` started inside the window
    /// and is still running after it.
    fn outlasts_window(&self, began: Instant) -> bool {
        self.deadline
            .get()
            .is_some_and(|end| began < *end && Instant::now() >= *end)
    }

    fn finished(&self, operations: u64) -> bool {
        match self.plan.limit {
            Limit::Duration(_) => self.past_deadline(),
            Limit::Operations(count) => operations >= count,
        }
    }
}

/// Item `index` of `items`, wrapping round; empty where there are none.
fn pick(items: &[String], index: usize) -> &str {
    items
        .get(index % items.len().max(1))
        .map_or("", String::as_str)
}

/// Runs `scenario` against a fresh database and bucket and two fresh replicas, hands each report to
/// `each` as it is made, and removes what it created whatever the outcome. `landing-rate` seeds
/// once and measures each of `paces` in turn, each once the landings of the one before have ended;
/// the other scenarios measure once and do not read `paces`.
///
/// # Errors
///
/// Fails where a service or replica cannot be set up, a replica dies, `each` fails, or the cleanup
/// fails.
pub async fn run(
    scenario: Scenario,
    plan: Plan,
    paces: &[Pace],
    server: Server<'_>,
    each: impl FnMut(Report) -> Result<(), Failure>,
) -> Result<(), Failure> {
    let database = Database::create().await?;
    let bucket = match Bucket::create().await {
        Ok(bucket) => bucket,
        Err(error) => {
            let _ = database.remove().await;
            return Err(error);
        }
    };
    let outcome = measure(scenario, plan, paces, server, &database, &bucket, each).await;
    let bucket_removed = bucket.remove().await;
    let database_removed = database.remove().await;
    outcome?;
    bucket_removed?;
    database_removed
}

/// The settings that make a replica verify Keycloak tokens itself and keep its own members.
fn oidc_settings() -> Result<Vec<(&'static str, String)>, Failure> {
    Ok(vec![
        (
            "CODEHUB_OIDC_ISSUER",
            services::env("CODEHUB_TEST_KEYCLOAK_ISSUER")?,
        ),
        (
            "CODEHUB_OIDC_AUDIENCE",
            services::env("CODEHUB_TEST_KEYCLOAK_AUDIENCE")?,
        ),
    ])
}

/// The settings of the external mode, with the introspection endpoint at `introspection`, the
/// decision point at `decisions` and its client's tokens from `tokens`.
fn external_settings(
    introspection: &str,
    decisions: &str,
    tokens: &Tokens,
) -> Result<Vec<(&'static str, String)>, Failure> {
    let issuer = services::env("CODEHUB_TEST_KEYCLOAK_ISSUER")?;
    let mut settings = vec![
        ("CODEHUB_IDENTITY", "introspection".to_owned()),
        ("CODEHUB_INTROSPECTION_ENDPOINT", introspection.to_owned()),
        (
            "CODEHUB_INTROSPECTION_CLIENT_ID",
            services::env("CODEHUB_TEST_KEYCLOAK_INTROSPECTION_CLIENT_ID")?,
        ),
        (
            "CODEHUB_INTROSPECTION_CLIENT_SECRET",
            services::env("CODEHUB_TEST_KEYCLOAK_INTROSPECTION_CLIENT_SECRET")?,
        ),
        ("CODEHUB_INTROSPECTION_ISSUER", issuer.clone()),
        (
            "CODEHUB_INTROSPECTION_AUDIENCE",
            services::env("CODEHUB_TEST_KEYCLOAK_AUDIENCE")?,
        ),
        ("CODEHUB_AUTHORISATION", "authzen".to_owned()),
        ("CODEHUB_AUTHZEN_URL", decisions.to_owned()),
    ];
    settings.extend(tokens.settings());
    Ok(settings)
}

/// The origin of `url` and its path: `http://host:port` and `/path`.
fn split_origin(url: &str) -> Result<(String, String), Failure> {
    let parsed: reqwest::Url = url
        .parse()
        .map_err(|_| Failure::new(format!("{url} is not a URL")))?;
    let origin = parsed.origin().ascii_serialization();
    Ok((origin, parsed.path().to_owned()))
}

/// A status that is not a success fails the setup.
fn check(step: &str, status: u16) -> Result<(), Failure> {
    if succeeded(status) {
        Ok(())
    } else {
        Err(Failure::new(format!("setup: {step} answered {status}")))
    }
}

async fn measure(
    scenario: Scenario,
    plan: Plan,
    paces: &[Pace],
    server: Server<'_>,
    database: &Database,
    bucket: &Bucket,
    mut each: impl FnMut(Report) -> Result<(), Failure>,
) -> Result<(), Failure> {
    let external = scenario == Scenario::External;
    let (settings, proxies) = if external {
        let keycloak = services::env("CODEHUB_TEST_KEYCLOAK_ISSUER")?;
        let (keycloak_origin, issuer_path) = split_origin(&keycloak)?;
        let (cerbos_origin, _) = split_origin(&services::env("CODEHUB_TEST_AUTHZEN_URL")?)?;
        let introspection = Proxy::start(&keycloak_origin).await?;
        let decisions = Proxy::start(&cerbos_origin).await?;
        let tokens = Tokens::start().await?;
        let endpoint = format!(
            "{}{issuer_path}/protocol/openid-connect/token/introspect",
            introspection.origin
        );
        (
            external_settings(&endpoint, &decisions.origin, &tokens)?,
            Some((introspection, decisions, tokens)),
        )
    } else {
        (oidc_settings()?, None)
    };

    let relay = if scenario == Scenario::LandingRate {
        // The delay starts after the seed, which it would only slow.
        Some(Relay::start(&database.address()?, Duration::ZERO).await?)
    } else {
        None
    };
    let database_url = database.url(relay.as_ref().map(|relay| relay.address.as_str()))?;
    let mut replicas = Vec::new();
    let tally = Tally::default();
    for number in 0..REPLICAS {
        let sink = match server.logs {
            Some(folder) => {
                let name = format!("{}-replica-{number}.log", scenario.name());
                Some(Sink::create(&folder.join(name), tally.clone())?)
            }
            None => None,
        };
        replicas.push(Replica::start(server.binary, &database_url, bucket, &settings, sink).await?);
    }
    let bases: Vec<String> = replicas
        .iter()
        .map(|replica| replica.base.clone())
        .collect();
    let context = Arc::new(Context {
        api: Api::new(),
        scenario,
        plan,
        bases,
        tokens: RwLock::new(tokens().await?),
        deadline: OnceLock::new(),
    });
    // Dropping the set when the run ends stops the refresh.
    let mut refresher = JoinSet::new();
    refresher.spawn(refresh_tokens(context.clone()));
    prepare(&context).await?;

    if let Some(relay) = &relay {
        seed_repository(&context).await?;
        if server.logs.is_some() {
            eprint!("loadtest: the seed\n{}", tally.take().lines());
        }
        save_metrics(server.logs, &context, "seeded").await?;
        let mut first = 0;
        for (round, pace) in (0..).zip(paces) {
            relay.set_delay(pace.database_delay);
            let probe = probe(&context, relay, round).await?;
            let round_trips_before = relay.round_trips();
            let ((total, arrivals), elapsed, cpu) =
                period(&mut replicas, |_| arrive(context.clone(), pace.rate, first)).await?;
            first += arrivals.started;
            let landed = arrivals.landed.len() as f64;
            let mut report = total.report(scenario.name(), 0, elapsed);
            report.postgres_cpu = Some(cpu);
            report.rate = Some(Rate {
                landings_per_second: pace.rate,
                files: plan.files,
                database_delay_ms: pace.database_delay.as_secs_f64() * 1000.0,
                arrivals: arrivals.started,
                arrival_to_landed: EndToEnd::of(arrivals.landed),
                max_in_flight: arrivals.max_in_flight,
                round_trips_per_land: RoundTrips::of(probe),
                round_trips_per_landing_over_run: ratio(
                    relay.round_trips() - round_trips_before,
                    landed,
                ),
            });
            report.server_log = server.logs.map(|_| tally.take());
            save_metrics(server.logs, &context, &format!("measurement-{round}")).await?;
            each(report)?;
        }
    } else {
        let before = proxies
            .as_ref()
            .map(|(introspection, decisions, _)| (introspection.count(), decisions.count()));
        let requests_before = context.api.requests();
        let (total, elapsed, cpu) = period(&mut replicas, |started| {
            if let Limit::Duration(length) = plan.limit {
                let _ = context.deadline.set(started + length);
            }
            drive(context.clone())
        })
        .await?;
        let mut report = total.report(scenario.name(), plan.agents, elapsed);
        report.postgres_cpu = Some(cpu);
        if let (
            Some((introspection, decisions, _)),
            Some((introspection_before, decisions_before)),
        ) = (&proxies, before)
        {
            report.external_calls = Some(ExternalCalls::new(
                context.api.requests() - requests_before,
                decisions.count() - decisions_before,
                introspection.count() - introspection_before,
            ));
        }
        report.server_log = server.logs.map(|_| tally.take());
        save_metrics(server.logs, &context, "end").await?;
        each(report)?;
    }
    for replica in replicas {
        replica.stop().await;
    }
    Ok(())
}

/// Writes what each replica's `/metrics` answers now to `<scenario>-<when>-replica-<n>.metrics`
/// in `folder`, where one is given: the figures count from the replica's start.
async fn save_metrics(folder: Option<&Path>, context: &Context, when: &str) -> Result<(), Failure> {
    let Some(folder) = folder else {
        return Ok(());
    };
    let http = crate::api::client();
    for (number, base) in context.bases.iter().enumerate() {
        let answer = http.get(format!("{base}/metrics")).send().await?;
        let text = answer.error_for_status()?.text().await?;
        let name = format!(
            "{}-{when}-replica-{number}.metrics",
            context.scenario.name()
        );
        std::fs::write(folder.join(name), text)?;
    }
    Ok(())
}

/// Starts `work` with the time it starts at, while watching the replicas, and answers what it
/// answered, how long it took and the PostgreSQL CPU meanwhile.
async fn period<T, Fut>(
    replicas: &mut [Replica],
    work: impl FnOnce(Instant) -> Fut,
) -> Result<(T, Duration, PostgresCpu), Failure>
where
    Fut: Future<Output = Result<T, Failure>>,
{
    let sampler = Sampler::start().await?;
    let started = Instant::now();
    let answer = tokio::select! {
        outcome = work(started) => outcome?,
        failure = watch(replicas) => return Err(failure),
    };
    let elapsed = started.elapsed();
    let cpu = sampler.stop().await?;
    // A replica that died at the very end is not seen by the watch.
    for replica in replicas.iter_mut() {
        if let Some(status) = replica.exited()? {
            return Err(Failure::new(format!("a replica exited: {status}")));
        }
    }
    Ok((answer, elapsed, PostgresCpu::of(cpu)))
}

/// Tokens for alice and bob, the first session's and the second's.
async fn tokens() -> Result<Vec<String>, Failure> {
    Ok(vec![
        services::token("TEST", "alice").await?,
        services::token("TEST", "bob").await?,
    ])
}

/// Fetches the tokens again every `TOKEN_REFRESH`; where that fails the old ones are kept, and the
/// requests they no longer pass fail the run.
async fn refresh_tokens(context: Arc<Context>) {
    loop {
        tokio::time::sleep(TOKEN_REFRESH).await;
        match tokens().await {
            Ok(fresh) => {
                *context
                    .tokens
                    .write()
                    .unwrap_or_else(PoisonError::into_inner) = fresh
            }
            Err(failure) => eprintln!("loadtest: fetching fresh tokens failed: {failure}"),
        }
    }
}

/// Waits until a replica is no longer running, and says how it ended.
async fn watch(replicas: &mut [Replica]) -> Failure {
    loop {
        tokio::time::sleep(WATCH).await;
        for replica in replicas.iter_mut() {
            match replica.exited() {
                Ok(Some(status)) => {
                    return Failure::new(format!("a replica exited during the run: {status}"));
                }
                Ok(None) => {}
                Err(error) => return error,
            }
        }
    }
}

/// Creates the organisation and repository, and what the scenario starts from.
async fn prepare(context: &Context) -> Result<(), Failure> {
    let admin = context.session(0);
    if context.scenario == Scenario::External {
        // The decision point lets alice create `acme/app`, and the organisation with it.
        check(
            "creating the repository",
            admin
                .administer(
                    Method::POST,
                    &format!("orgs/{ORGANISATION}/repos"),
                    &json!({ "name": REPOSITORY }),
                )
                .await,
        )?;
    } else {
        check(
            "creating the organisation",
            admin
                .administer(Method::POST, "orgs", &json!({ "name": ORGANISATION }))
                .await,
        )?;
        check(
            "creating the repository",
            admin
                .administer(
                    Method::POST,
                    &format!("orgs/{ORGANISATION}/repos"),
                    &json!({ "name": REPOSITORY }),
                )
                .await,
        )?;
        // bob's session, the second token's, names bob's principal.
        let bob = context
            .session(1)
            .principal_id()
            .await
            .ok_or_else(|| Failure::new("setup: bob's principal id was not answered"))?;
        check(
            "adding bob",
            admin
                .administer(
                    Method::PUT,
                    &format!("orgs/{ORGANISATION}/members"),
                    &json!({ "principal": bob, "role": "member" }),
                )
                .await,
        )?;
        check(
            "granting bob",
            admin
                .administer(
                    Method::PUT,
                    &format!("orgs/{ORGANISATION}/repos/{REPOSITORY}/grants"),
                    &json!({ "principal": bob, "prefix": "", "access": "write" }),
                )
                .await,
        )?;
    }
    // The first request to a replica is slower than the rest: it fetches the issuer's keys. One
    // request to each replica keeps that start-up latency out of the figures.
    for replica in 0..REPLICAS {
        context.session(replica).log("warm-up").await;
    }
    match context.scenario {
        Scenario::SameFile => {
            let text: String = (0..context.plan.agents * OWNED_LINES)
                .map(|line| format!("line {line}\n"))
                .collect();
            seed(&admin, &[("shared.txt".to_owned(), text)]).await
        }
        Scenario::ReadHeavy => {
            let files: Vec<(String, String)> = (0..SEEDED_FILES)
                .map(|number| (seeded(number), format!("seeded file {number}\n")))
                .collect();
            seed(&admin, &files).await
        }
        Scenario::Disjoint | Scenario::External | Scenario::LandingRate => Ok(()),
    }
}

fn seeded(number: u64) -> String {
    format!("seed/file-{number}.txt")
}

/// Lands `files` in one landing.
async fn seed(session: &Session<'_>, files: &[(String, String)]) -> Result<(), Failure> {
    for (path, text) in files {
        check(
            "staging a seed file",
            session.stage("seed", path, text.as_bytes()).await,
        )?;
    }
    check(
        "landing the seed",
        session.land("seed", "seed").await.status,
    )
}

/// The path of seeded file `number` of `landing-rate`: a hundred files to a folder, a hundred
/// folders to a folder above.
fn seeded_path(number: u64) -> String {
    format!(
        "tree/{}/{}/file-{number}.txt",
        number / 10_000,
        number / 100 % 100
    )
}

/// Seeds the repository with the plan's count of files, in drafts of `SEED_BATCH`, `SEED_DRAFTS`
/// at once, and reads the first and the last back.
async fn seed_repository(context: &Arc<Context>) -> Result<(), Failure> {
    let began = Instant::now();
    let count = context.plan.files;
    let next = Arc::new(AtomicU64::new(0));
    let landed = Arc::new(AtomicU64::new(0));
    let mut workers: JoinSet<Result<(), Failure>> = JoinSet::new();
    for worker in 0..SEED_DRAFTS {
        let (context, next, landed) = (context.clone(), next.clone(), landed.clone());
        workers.spawn(async move {
            loop {
                let first = next.fetch_add(SEED_BATCH, Ordering::Relaxed);
                if first >= count {
                    return Ok(());
                }
                let last = (first + SEED_BATCH).min(count);
                seed_batch(&context, worker, first..last).await?;
                let done = landed.fetch_add(last - first, Ordering::Relaxed) + last - first;
                if done * 10 / count > (done - (last - first)) * 10 / count {
                    eprintln!("loadtest: seeded {done} of {count} files");
                }
            }
        });
    }
    while let Some(joined) = workers.join_next().await {
        joined.map_err(|error| Failure::new(format!("a seeding task failed: {error}")))??;
    }
    let session = context.session(0);
    for number in [0, count.saturating_sub(1)] {
        let (status, _) = session.read(&seeded_path(number)).await;
        check("reading a seeded file back", status)?;
    }
    eprintln!(
        "loadtest: seeded {count} files in {:.1} s",
        began.elapsed().as_secs_f64()
    );
    Ok(())
}

/// Stages the files numbered `numbers` in a draft of their own as `worker` and lands it, landing
/// again while it loses the swap on `main` to another batch. Each request takes the current token:
/// a batch can outlast one.
async fn seed_batch(
    context: &Context,
    worker: usize,
    numbers: std::ops::Range<u64>,
) -> Result<(), Failure> {
    let draft = format!("seed-{}", numbers.start);
    for number in numbers {
        let text = format!("seeded file {number}\n");
        check(
            "staging a seed file",
            context
                .session(worker)
                .stage(&draft, &seeded_path(number), text.as_bytes())
                .await,
        )?;
    }
    for _ in 0..ATTEMPTS {
        let landing = context.session(worker).land(&draft, "seed").await;
        if !landing.lost_swap {
            return check("landing a seed batch", landing.status);
        }
    }
    Err(Failure::new("setup: a seed batch lost every swap it tried"))
}

/// Stages and lands the `PROBES` landings of measurement `round` one at a time, and counts the
/// database round trips each land request makes.
async fn probe(context: &Context, relay: &Relay, round: u64) -> Result<Vec<u64>, Failure> {
    let session = context.session(0);
    let mut recorder = Recorder::default();
    let mut counts = Vec::new();
    for number in round * PROBES..(round + 1) * PROBES {
        let draft = format!("probe-{number}");
        if !stage(
            &session,
            &mut recorder,
            0,
            number,
            &draft,
            Work::Seeded,
            context,
        )
        .await
        {
            return Err(Failure::new("setup: staging a probe failed"));
        }
        let before = relay.round_trips();
        let landing = session.land(&draft, "probe").await;
        counts.push(relay.round_trips() - before);
        check("landing a probe", landing.status)?;
    }
    Ok(counts)
}

/// Runs an agent for each of the plan's agents until each stops, and merges what they recorded.
async fn drive(context: Arc<Context>) -> Result<Recorder, Failure> {
    let mut agents = JoinSet::new();
    for index in 0..context.plan.agents {
        agents.spawn(agent(context.clone(), index));
    }
    let mut total = Recorder::default();
    while let Some(joined) = agents.join_next().await {
        total.merge(joined.map_err(|error| Failure::new(format!("an agent failed: {error}")))?);
    }
    Ok(total)
}

/// What came of the landings `landing-rate` started.
pub struct Arrivals {
    /// Landings started.
    pub started: u64,
    /// Each success's time from its scheduled start.
    pub landed: Vec<Duration>,
    /// The most running at once.
    pub max_in_flight: usize,
}

/// When each landing starts, from the start of the run: one every `1 / rate` seconds, for
/// `limit`'s length or its count.
fn schedule(rate: f64, limit: Limit) -> Vec<Duration> {
    let at = |number: u64| Duration::from_secs_f64(number as f64 / rate);
    match limit {
        Limit::Operations(count) => (0..count).map(at).collect(),
        Limit::Duration(length) => (0..)
            .map(at)
            .take_while(|offset| *offset < length)
            .collect(),
    }
}

/// Starts `begin(number, due)` at each offset of `offsets` from now, without waiting for the ones
/// before to end, and answers what each answered, in order, with the most that ran at once.
async fn open_loop<T, F, Fut>(
    offsets: &[Duration],
    mut begin: F,
) -> Result<(Vec<T>, usize), Failure>
where
    F: FnMut(usize, Instant) -> Fut,
    Fut: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let start = Instant::now();
    let running = Arc::new(AtomicUsize::new(0));
    let most = Arc::new(AtomicUsize::new(0));
    let mut tasks = JoinSet::new();
    for (number, offset) in offsets.iter().enumerate() {
        let due = start + *offset;
        tokio::time::sleep_until(due.into()).await;
        let work = begin(number, due);
        let (running, most) = (running.clone(), most.clone());
        tasks.spawn(async move {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            most.fetch_max(now, Ordering::SeqCst);
            let answer = work.await;
            running.fetch_sub(1, Ordering::SeqCst);
            (number, answer)
        });
    }
    let mut answers = Vec::with_capacity(offsets.len());
    while let Some(joined) = tasks.join_next().await {
        answers.push(joined.map_err(|error| Failure::new(format!("a landing failed: {error}")))?);
    }
    answers.sort_by_key(|(number, _)| *number);
    Ok((
        answers.into_iter().map(|(_, answer)| answer).collect(),
        most.load(Ordering::SeqCst),
    ))
}

/// Starts landings of `landing-rate` at `rate` and waits for every one to end; they are numbered
/// from `first`, so each measurement's drafts and files differ from the ones before.
async fn arrive(
    context: Arc<Context>,
    rate: f64,
    first: u64,
) -> Result<(Recorder, Arrivals), Failure> {
    let offsets = schedule(rate, context.plan.limit);
    let (answers, max_in_flight) = open_loop(&offsets, |number, due| {
        let context = context.clone();
        async move { arrival(&context, first + number as u64, due).await }
    })
    .await?;
    let mut total = Recorder::default();
    let mut landed = Vec::new();
    for (recorder, took) in answers {
        total.merge(recorder);
        landed.extend(took);
    }
    Ok((
        total,
        Arrivals {
            started: offsets.len() as u64,
            landed,
            max_in_flight,
        },
    ))
}

/// One landing of `landing-rate`, due at `due`: what it recorded, and its time from `due` to its
/// success where it succeeded.
async fn arrival(context: &Context, number: u64, due: Instant) -> (Recorder, Option<Duration>) {
    let mut recorder = Recorder::default();
    let agent = number as usize;
    let session = context.session(agent);
    let mut drafts = 0;
    let outcome = land(
        &session,
        &mut recorder,
        agent,
        number,
        &mut drafts,
        Work::Seeded,
        context,
    )
    .await;
    recorder.operation();
    let took = (outcome == Outcome::Done).then(|| due.elapsed());
    (recorder, took)
}

/// What one agent does until it is told to stop; stops early on a status it did not expect.
async fn agent(context: Arc<Context>, index: usize) -> Recorder {
    let mut recorder = Recorder::default();
    let mut random = Random::new(index);
    let mut drafts = 0;
    let mut operations = 0;
    while !context.finished(operations) {
        let session = context.session(index);
        let outcome = match context.scenario {
            Scenario::Disjoint => {
                land(
                    &session,
                    &mut recorder,
                    index,
                    operations,
                    &mut drafts,
                    Work::Own,
                    &context,
                )
                .await
            }
            Scenario::SameFile => {
                land(
                    &session,
                    &mut recorder,
                    index,
                    operations,
                    &mut drafts,
                    Work::Shared,
                    &context,
                )
                .await
            }
            Scenario::External => {
                land(
                    &session,
                    &mut recorder,
                    index,
                    operations,
                    &mut drafts,
                    Work::Many,
                    &context,
                )
                .await
            }
            // `landing-rate` starts no agents, its landings start in `arrive`; one would stop at once.
            Scenario::LandingRate => Outcome::Failed,
            Scenario::ReadHeavy => {
                let roll = random.below(100);
                let path = seeded(random.below(SEEDED_FILES));
                if roll < 45 {
                    let started = Instant::now();
                    let (status, _) = session.read(&path).await;
                    recorder.record(Kind::Read, started.elapsed(), status);
                    Outcome::of(status)
                } else if roll < 90 {
                    let started = Instant::now();
                    let status = session.log(&path).await;
                    recorder.record(Kind::Log, started.elapsed(), status);
                    Outcome::of(status)
                } else {
                    land(
                        &session,
                        &mut recorder,
                        index,
                        operations,
                        &mut drafts,
                        Work::Own,
                        &context,
                    )
                    .await
                }
            }
        };
        if outcome != Outcome::Cut {
            recorder.operation();
            operations += 1;
        }
        if outcome != Outcome::Done {
            break;
        }
    }
    recorder
}

/// Stages `work` in a draft and lands it; where the landing answers 409 the work is staged again in
/// a fresh draft. A lost swap (`main moved while landing`) leaves the draft intact, so the same
/// draft is landed again and rebased onto the new `main`; any other 409, a conflict, stages the
/// work again in a fresh draft, because a failed landing leaves its draft on the base it had. The
/// two are counted apart. The landing stops where the run's time is up.
async fn land(
    session: &Session<'_>,
    recorder: &mut Recorder,
    agent: usize,
    operation: u64,
    drafts: &mut u64,
    work: Work,
    context: &Context,
) -> Outcome {
    let mut lost_swaps = 0;
    let mut conflicts = 0;
    let mut draft: Option<String> = None;
    let mut first_land: Option<Instant> = None;
    loop {
        let name = if let Some(name) = &draft {
            name.clone()
        } else {
            *drafts += 1;
            let name = format!("agent-{agent}-{drafts}");
            if !stage(session, recorder, agent, operation, &name, work, context).await {
                recorder.gave_up(lost_swaps, conflicts);
                return Outcome::Failed;
            }
            draft = Some(name.clone());
            name
        };
        let started = Instant::now();
        let began = *first_land.get_or_insert(started);
        let landing = session.land(&name, "load").await;
        recorder.record(Kind::Land, started.elapsed(), landing.status);
        if succeeded(landing.status) {
            recorder.landed(began.elapsed(), lost_swaps, conflicts);
            if context.outlasts_window(began) {
                recorder.ran_past_window();
            }
            return Outcome::Done;
        }
        if landing.status != 409 {
            recorder.gave_up(lost_swaps, conflicts);
            return Outcome::Failed;
        }
        if landing.lost_swap {
            lost_swaps += 1;
        } else {
            conflicts += 1;
            draft = None;
        }
        if context.past_deadline() {
            recorder.gave_up(lost_swaps, conflicts);
            if context.outlasts_window(began) {
                recorder.ran_past_window();
            }
            return Outcome::Cut;
        }
        if lost_swaps + conflicts >= ATTEMPTS {
            recorder.gave_up(lost_swaps, conflicts);
            recorder.abandoned();
            return Outcome::Failed;
        }
    }
}

/// Stages one attempt of `work` in `draft`; whether every call succeeded.
async fn stage(
    session: &Session<'_>,
    recorder: &mut Recorder,
    agent: usize,
    operation: u64,
    draft: &str,
    work: Work,
    context: &Context,
) -> bool {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    match work {
        Work::Own => files.push((
            format!("agent-{agent}/op-{operation}.txt"),
            format!("agent {agent} operation {operation}\n").into_bytes(),
        )),
        Work::Many => {
            for number in 0..context.plan.paths_per_landing {
                files.push((
                    format!("docs/agent-{agent}/op-{operation}-{number}.txt"),
                    format!("agent {agent} operation {operation} file {number}\n").into_bytes(),
                ));
            }
        }
        Work::Seeded => {
            let files_in_repository = context.plan.files.max(1);
            let per_landing = context.plan.paths_per_landing as u64;
            for slot in 0..per_landing {
                files.push((
                    seeded_path((operation * per_landing + slot) % files_in_repository),
                    format!("{draft} file {slot}\n").into_bytes(),
                ));
            }
        }
        Work::Shared => {
            // The draft is based on `main` as it stands at its first staging, so a marker is staged
            // first; the shared file is read after, and what it holds is at least as new as the base.
            let marker = (
                format!("agent-{agent}/marker.txt"),
                format!("operation {operation}\n").into_bytes(),
            );
            if !stage_file(session, recorder, draft, &marker).await {
                return false;
            }
            let started = Instant::now();
            let (status, bytes) = session.read("shared.txt").await;
            recorder.record(Kind::Read, started.elapsed(), status);
            if !succeeded(status) {
                return false;
            }
            let text = replace_lines(
                &String::from_utf8_lossy(&bytes),
                agent * OWNED_LINES,
                OWNED_LINES,
                &format!("agent {agent} operation {operation}"),
            );
            files.push(("shared.txt".to_owned(), text.into_bytes()));
        }
    }
    for file in &files {
        if !stage_file(session, recorder, draft, file).await {
            return false;
        }
    }
    true
}

async fn stage_file(
    session: &Session<'_>,
    recorder: &mut Recorder,
    draft: &str,
    (path, content): &(String, Vec<u8>),
) -> bool {
    let started = Instant::now();
    let status = session.stage(draft, path, content).await;
    recorder.record(Kind::Stage, started.elapsed(), status);
    succeeded(status)
}

/// `text` with the `count` lines from line `from` replaced by `count` lines that begin with
/// `label`; the other lines are as they were.
fn replace_lines(text: &str, from: usize, count: usize, label: &str) -> String {
    text.lines()
        .enumerate()
        .map(|(number, line)| {
            if (from..from + count).contains(&number) {
                format!("{label} line {number}\n")
            } else {
                format!("{line}\n")
            }
        })
        .collect()
}

/// A xorshift generator, seeded by the agent so a run's choices repeat.
struct Random(u64);

impl Random {
    fn new(agent: usize) -> Self {
        Self((agent as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15))
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % bound
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_only_the_lines_an_agent_owns() {
        let text = "a\nb\nc\nd\ne\n";
        assert_eq!(
            replace_lines(text, 1, 2, "x"),
            "a\nx line 1\nx line 2\nd\ne\n"
        );
        // The control: a range beyond the text changes nothing.
        assert_eq!(replace_lines(text, 9, 2, "x"), text);
    }

    #[test]
    fn picks_round_robin_and_never_fails_on_none() {
        let items = vec!["a".to_owned(), "b".to_owned()];
        assert_eq!(pick(&items, 0), "a");
        assert_eq!(pick(&items, 3), "b");
        assert_eq!(pick(&[], 5), "");
    }

    #[test]
    fn stays_below_its_bound_and_differs_between_agents() {
        let mut first = Random::new(0);
        let mut second = Random::new(1);
        let mut differs = false;
        for _ in 0..100 {
            let a = first.below(100);
            assert!(a < 100);
            differs |= a != second.below(100);
        }
        assert!(differs);
    }

    #[test]
    fn splits_a_url_into_origin_and_path() {
        let (origin, path) = split_origin("http://127.0.0.1:18081/realms/codehub").unwrap();
        assert_eq!(origin, "http://127.0.0.1:18081");
        assert_eq!(path, "/realms/codehub");
    }

    #[test]
    fn schedules_landings_evenly_at_the_rate_for_a_length_or_a_count() {
        let offsets = schedule(3.5, Limit::Duration(Duration::from_secs(2)));
        assert_eq!(offsets.len(), 7);
        assert_eq!(offsets.first(), Some(&Duration::ZERO));
        let gap = offsets[1] - offsets[0];
        assert!((gap.as_secs_f64() - 1.0 / 3.5).abs() < 1e-9, "{gap:?}");
        // Each start is placed from the run's start, so rounding does not add up across them.
        assert!(
            offsets
                .windows(2)
                .all(|pair| (pair[1] - pair[0]).abs_diff(gap) <= Duration::from_nanos(1))
        );
        assert!(
            offsets
                .iter()
                .all(|offset| *offset < Duration::from_secs(2))
        );
        assert_eq!(schedule(35.0, Limit::Operations(5)).len(), 5);
    }

    #[tokio::test]
    async fn starts_each_landing_on_time_however_long_the_ones_before_take() {
        // Five starts 50 ms apart, each taking a second: all five run at once.
        let offsets = schedule(20.0, Limit::Operations(5));
        let (answers, most) = open_loop(&offsets, |number, due| async move {
            let late = due.elapsed();
            tokio::time::sleep(Duration::from_secs(1)).await;
            (number, late)
        })
        .await
        .unwrap();
        assert_eq!(answers.len(), 5);
        for (index, (number, late)) in answers.iter().enumerate() {
            assert_eq!(*number, index);
            assert!(*late < Duration::from_millis(500), "{late:?}");
        }
        assert_eq!(most, 5);

        // The control: starts further apart than each takes never overlap.
        let (_, most) = open_loop(
            &[Duration::ZERO, Duration::from_millis(300)],
            |_, _| async {
                tokio::time::sleep(Duration::from_millis(20)).await;
            },
        )
        .await
        .unwrap();
        assert_eq!(most, 1);
    }

    #[test]
    fn puts_a_hundred_seeded_files_in_each_folder() {
        assert_eq!(seeded_path(0), "tree/0/0/file-0.txt");
        assert_eq!(seeded_path(99), "tree/0/0/file-99.txt");
        assert_eq!(seeded_path(100), "tree/0/1/file-100.txt");
        assert_eq!(seeded_path(999_999), "tree/99/99/file-999999.txt");
        let paths: std::collections::BTreeSet<String> = (0..20_000).map(seeded_path).collect();
        assert_eq!(paths.len(), 20_000);
    }
}
