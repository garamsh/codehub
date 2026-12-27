//! The HTTP JSON API (ADR 0015, ADR 0024): a router that translates requests to the driving ports
//! and their answers back. It holds no subject matter, binds no socket and reads no
//! configuration.

mod changesets;
mod checks;
mod dpop;
mod extract;
mod health;
mod job_api;
mod jobs;
mod jwks;
mod members;
mod npm;
mod observe;
mod overload;
mod principal;
mod problem;
mod proposals;
mod registry;
mod releases;
mod repositories;
mod runners;
mod runs;
mod secrets;
mod source_control;
mod workspace;

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use app::port::driving::checks::Checks;
use app::port::driving::checks::job_api::JobApi;
use app::port::driving::checks::jobs::Jobs;
use app::port::driving::checks::runners::Runners;
use app::port::driving::checks::runs::Runs;
use app::port::driving::checks::secrets::Secrets;
use app::port::driving::organisation::authentication::Authentication;
use app::port::driving::organisation::members::Members;
use app::port::driving::organisation::repositories::Repositories;
use app::port::driving::registry::registry_token::RegistryToken;
use app::port::driving::workspaces::repository_list::RepositoryList;
use app::port::driving::workspaces::source_control::SourceControl;
use async_trait::async_trait;
use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing;
use jwt_signer::Signer;

use crate::problem::Problem;

pub use crate::extract::Workload;
pub use crate::jwks::{JobKeys, published_keys};
pub use crate::npm::{NpmRegistry, Publishing};
pub use crate::overload::{AcceptRate, Admission, InFlight, Limits, registration_body_bytes};

/// The dependencies the readiness probe asks about.
#[async_trait]
pub trait Readiness: Send + Sync {
    /// Whether every dependency of the server answers now.
    ///
    /// # Errors
    ///
    /// [`NotReady`] naming the dependency that did not answer.
    async fn check(&self) -> Result<(), NotReady>;
}

/// Why the server is not ready: the short reason `/readyz` answers 503 with.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct NotReady(pub &'static str);

/// The metrics the process has recorded, rendered for a scrape.
pub trait Scrape: Send + Sync {
    /// The metrics in the Prometheus text exposition format.
    fn render(&self) -> String;
}

/// A wait for a [`Duration`], which the composition site supplies from its runtime: this crate
/// names no timer of its own.
pub type Pause = Pin<Box<dyn Future<Output = ()> + Send>>;

/// How the runner API holds a claim that finds no job, and what it tells a runner to do.
#[derive(Clone, Copy)]
pub struct RunnerSettings {
    /// How long a claim is held before it is answered with no job.
    pub hold: Duration,
    /// How long to wait between attempts to claim while holding.
    pub retry_interval: Duration,
    /// How often a runner is told to heartbeat, in whole seconds. The jobs service's lease is
    /// longer.
    pub heartbeat_interval: Duration,
    /// Waits for the duration given.
    pub pause: fn(Duration) -> Pause,
    /// Whether a runner may call with a bearer token. Where it may not, a runner route answers
    /// only a request that [`Workload`] marks, which the mTLS listener's routes are (issue #436).
    pub bearer: bool,
}

/// What the router serves: every driving port it translates requests to, the settings of the
/// runner API and the readiness probe. The router owns the state for as long as it lives and
/// shares it between requests.
pub struct ApiState {
    /// Identifies the caller of every route but the probes.
    pub authentication: Arc<dyn Authentication>,
    /// Finds, describes and lists the repositories and the organisations, and creates them.
    pub repositories: Arc<dyn Repositories>,
    /// Lists an organisation's repositories with where each one's `main` points.
    pub repository_list: Arc<dyn RepositoryList>,
    /// Administers members and their grants.
    pub members: Arc<dyn Members>,
    /// Serves the drafts, the landing and the reads of source control.
    pub source_control: Arc<dyn SourceControl>,
    /// Registers and lists runners.
    pub runners: Arc<dyn Runners>,
    /// Serves the runner's job conversation.
    pub jobs: Arc<dyn Jobs>,
    /// Serves a job's own agent, to its job token.
    pub job_api: Arc<dyn JobApi>,
    /// Serves the checks and refs of a repository.
    pub checks: Arc<dyn Checks>,
    /// Starts, reads and cancels the runs of a workspace.
    pub runs: Arc<dyn Runs>,
    /// Administers the job secrets of a repository.
    pub secrets: Arc<dyn Secrets>,
    /// Issues the registry's tokens; `None` where the server is not configured to, and the token
    /// endpoint answers 404.
    pub registry_token: Option<Arc<dyn RegistryToken>>,
    /// How a runner's claim is held.
    pub settings: RunnerSettings,
    /// Asked on every request to `/readyz`.
    pub readiness: Arc<dyn Readiness>,
    /// The limits of this process on how much it is asked (ADR 0055).
    pub limits: Limits,
    /// Serves the organisations' npm registries (ADR 0109); `None` where the server is not
    /// configured to, and every npm route answers 404 to a caller it identifies.
    pub npm: Option<Arc<NpmRegistry>>,
    /// The URL clients reach the server at, such as `https://codehub.example.com`, with no
    /// trailing `/`: a DPoP proof must name it followed by the request's path (RFC 9449 §4.3).
    /// `None` where it is not configured, and every request with a DPoP proof is refused.
    pub public_url: Option<String>,
}

/// Declares a router's routes once, as both the router and its list of routes, so the two cannot
/// differ.
macro_rules! routes {
    (
        $list:ident, $routed:ident, $state:ty;
        $($path:literal => $first:ident($first_handler:expr) $(, $rest:ident($rest_handler:expr))*;)+
    ) => {
        /// Every route of the router: its path template and the lowercase names of its methods.
        pub const $list: &[(&str, &[&str])] = &[
            $(($path, &[stringify!($first) $(, stringify!($rest))*])),+
        ];

        fn $routed() -> Router<$state> {
            Router::new()$(
                .route($path, routing::$first($first_handler)$(.$rest($rest_handler))*)
            )+
        }
    };
}

routes! {
    ROUTES, routed, Arc<ApiState>;
    "/v1/openapi.json" => get(openapi);
    "/v1/principal" => get(principal::own);
    "/v1/orgs" => post(repositories::create_organisation), get(repositories::organisations);
    "/v1/orgs/{org}" => delete(repositories::delete_organisation);
    "/v1/orgs/{org}/undelete" => post(repositories::undelete_organisation);
    "/v1/orgs/{org}/repos" =>
        post(repositories::create_repository), get(repositories::list_repositories);
    "/v1/orgs/{org}/repos/{repo}" =>
        get(repositories::repository), patch(repositories::describe_repository),
        delete(repositories::delete_repository);
    "/v1/orgs/{org}/repos/{repo}/undelete" => post(repositories::undelete_repository);
    "/v1/orgs/{org}/members" =>
        get(members::list_members), put(members::add_member), delete(members::remove_member);
    "/v1/orgs/{org}/repos/{repo}/grants" =>
        get(members::list_grants), put(members::add_grant), delete(members::remove_grant);
    "/v1/orgs/{org}/teams" => get(members::list_teams);
    "/v1/orgs/{org}/teams/{team}" =>
        put(members::create_team), delete(members::delete_team);
    "/v1/orgs/{org}/teams/{team}/members" =>
        get(members::list_team_members), put(members::add_team_member), delete(members::remove_team_member);
    "/v1/orgs/{org}/repos/{repo}/teams/{team}/grants" =>
        put(members::add_team_grant), delete(members::remove_team_grant);
    "/v1/orgs/{org}/repos/{repo}/public" =>
        put(members::make_public), delete(members::make_private);
    "/v1/orgs/{org}/repos/{repo}/uploads" => post(source_control::request_uploads);
    "/v1/orgs/{org}/repos/{repo}/uploads/accept" => post(source_control::accept_uploads);
    "/v1/orgs/{org}/repos/{repo}/uploads/files" => post(source_control::register_file);
    "/v1/orgs/{org}/repos/{repo}/uploads/files/{id}" => get(source_control::registered_file);
    "/v1/orgs/{org}/repos/{repo}/drafts/{draft}/files/{*path}" =>
        put(source_control::stage_file), delete(source_control::stage_deletion);
    "/v1/orgs/{org}/repos/{repo}/drafts/{draft}" =>
        put(workspace::open), get(workspace::read), delete(workspace::discard);
    "/v1/orgs/{org}/repos/{repo}/drafts/{draft}/description" => put(workspace::describe);
    "/v1/orgs/{org}/repos/{repo}/drafts/{draft}/snapshot" => post(workspace::snapshot);
    "/v1/orgs/{org}/repos/{repo}/drafts/{draft}/changes/{*path}" =>
        delete(workspace::restore);
    "/v1/orgs/{org}/repos/{repo}/drafts/{draft}/diff" => get(workspace::diff);
    "/v1/orgs/{org}/repos/{repo}/drafts/{draft}/land" => post(source_control::land);
    "/v1/orgs/{org}/repos/{repo}/changesets/{id}/files" => get(workspace::list_files);
    "/v1/orgs/{org}/repos/{repo}/changesets" => get(changesets::list);
    "/v1/orgs/{org}/repos/{repo}/changesets/{id}" => get(changesets::get);
    "/v1/orgs/{org}/repos/{repo}/changesets/{id}/tree" => get(changesets::tree);
    "/v1/orgs/{org}/repos/{repo}/changesets/{id}/diff" => get(changesets::diff);
    "/v1/orgs/{org}/repos/{repo}/changesets/{id}/blame/{*path}" => get(source_control::blame);
    "/v1/orgs/{org}/repos/{repo}/files/{*path}" => get(source_control::read_file);
    "/v1/orgs/{org}/repos/{repo}/history/{*path}" => get(source_control::history);
    "/v1/orgs/{org}/runners" => post(runners::register), get(runners::list);
    "/v1/orgs/{org}/runners/{id}" => delete(runners::remove);
    "/v1/orgs/{org}/pools" => post(runners::create_pool), get(runners::pools);
    "/v1/orgs/{org}/pools/{pool}" => put(runners::change_pool), delete(runners::remove_pool);
    "/v1/orgs/{org}/pools/{pool}/runners" => get(runners::pool_runners);
    "/v1/orgs/{org}/repos/{repo}/changesets/{id}/checks" => get(checks::list);
    "/v1/orgs/{org}/repos/{repo}/jobs/{id}/cancel" => post(checks::cancel);
    "/v1/orgs/{org}/repos/{repo}/refs" => get(releases::list);
    "/v1/orgs/{org}/repos/{repo}/refs/{name}" => get(checks::reference);
    "/v1/orgs/{org}/repos/{repo}/refs/last-green/{*path}" => get(checks::folder_reference);
    "/v1/orgs/{org}/repos/{repo}/refs/release/{*name}" =>
        put(releases::put), delete(releases::delete);
    "/v1/orgs/{org}/repos/{repo}/proposals" => get(proposals::list);
    "/v1/orgs/{org}/repos/{repo}/proposals/{name}/checks/plan" => get(checks::proposal_plan);
    "/v1/orgs/{org}/repos/{repo}/refs/proposal/{*name}" =>
        put(proposals::put), delete(proposals::delete);
    "/v1/orgs/{org}/repos/{repo}/drafts/{draft}/checks/plan" => get(checks::plan);
    "/v1/orgs/{org}/repos/{repo}/drafts/{draft}/runs" => post(runs::start);
    "/v1/orgs/{org}/repos/{repo}/drafts/{draft}/runs/latest" => get(runs::latest);
    "/v1/orgs/{org}/repos/{repo}/runs/{id}" => get(runs::get);
    "/v1/orgs/{org}/repos/{repo}/runs/{id}/cancel" => post(runs::cancel);
    "/v1/orgs/{org}/repos/{repo}/runs/{id}/files" => get(runs::files);
    "/v1/orgs/{org}/repos/{repo}/secrets" => get(secrets::list);
    "/v1/orgs/{org}/repos/{repo}/secrets/{name}" => put(secrets::put), delete(secrets::delete);
}

/// Every route of the registry's token endpoint, which [`router`] and [`api_router`] serve beside
/// [`ROUTES`]: its path template and the lowercase names of its methods. It is declared apart
/// because a method it does not take is answered with the `Allow` header the endpoint's protocol
/// asks for.
pub const REGISTRY_ROUTES: &[(&str, &[&str])] = &[(registry::PATH, &["get"])];

fn registry_routed() -> Router<Arc<ApiState>> {
    Router::new().route(
        registry::PATH,
        routing::get(registry::token).fallback(registry::not_get),
    )
}

routes! {
    NPM_ROUTES, npm_routed, Arc<ApiState>;
    "/v1/npm/{org}/{package}" => get(npm::read), put(npm::publish);
    "/v1/npm/{org}/{package}/-rev/{rev}" => put(npm::unchanged), delete(npm::unchanged);
    "/v1/npm/{org}/{package}/{name}/-/{file}" => get(npm::tarball);
    "/v1/npm/{org}/{package}/{name}/-/{file}/-rev/{rev}" => delete(npm::unchanged);
    "/v1/npm/{org}/-/package/{package}/dist-tags" => get(npm::dist_tags);
    "/v1/npm/{org}/-/package/{package}/dist-tags/{tag}" => put(npm::set_tag), delete(npm::remove_tag);
}

/// The routes of [`NPM_ROUTES`], with no limit of the settings on a body: a publication carries
/// its tarball, and the handler reads it up to the registry's own limit.
fn npm_bounded() -> Router<Arc<ApiState>> {
    npm_routed().layer(DefaultBodyLimit::disable())
}

routes! {
    RUNNER_ROUTES, runner_routed, Arc<ApiState>;
    "/v1/runner/jobs/claim" => post(jobs::claim);
    "/v1/runner/jobs/{id}/heartbeat" => post(jobs::heartbeat);
    "/v1/runner/jobs/{id}/result" => post(jobs::report);
    "/v1/runner/jobs/{id}/release" => post(jobs::release);
    "/v1/runner/jobs/held" => post(jobs::held);
}

routes! {
    JOB_ROUTES, job_routed, Arc<ApiState>;
    "/v1/job/{id}" => get(job_api::describe);
    "/v1/job/{id}/uploads" => post(job_api::uploads);
    "/v1/job/{id}/uploads/accept" => post(job_api::accept_uploads);
    "/v1/job/{id}/uploads/files" => post(job_api::register_file);
    "/v1/job/{id}/uploads/files/{file}" => get(job_api::registered_file);
    "/v1/job/{id}/result" => post(job_api::report);
    "/v1/job/{id}/secrets" => get(secrets::job_secrets);
    "/v1/job/{id}/identity-token" => get(job_api::identity_token);
}

routes! {
    HEALTH_ROUTES, health_routed, Arc<dyn Readiness>;
    "/healthz" => get(health::live);
    "/readyz" => get(health::ready);
}

routes! {
    METRICS_ROUTES, metrics_routed, Arc<dyn Scrape>;
    "/metrics" => get(observe::scrape);
}

routes! {
    JWKS_ROUTES, jwks_routed, Arc<dyn Signer>;
    "/.well-known/jwks.json" => get(jwks::keys);
}

routes! {
    REGISTRY_JWKS_ROUTES, registry_jwks_routed, Arc<dyn Signer>;
    "/registry/jwks.json" => get(jwks::keys);
}

routes! {
    JOB_KEYS_ROUTES, job_keys_routed, JobKeys;
    "/.well-known/job-jwks.json" => get(jwks::job_keys);
    "/.well-known/openid-configuration" => get(jwks::discovery);
}

/// Serves the codehub API's document from `api-spec` (ADR 0090); the job API's document is
/// published there and not served.
async fn openapi() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/json")],
        api_spec::OPENAPI,
    )
}

async fn no_route() -> Problem {
    Problem::no_route()
}

/// A server with no dependency to ask about, which is always ready.
#[async_trait]
impl Readiness for () {
    async fn check(&self) -> Result<(), NotReady> {
        Ok(())
    }
}

/// `routes` over `state`, with the probes over the state's readiness, and a fallback for a request
/// no route matches.
fn serve(routes: Router<Arc<ApiState>>, state: Arc<ApiState>) -> Router {
    let readiness = Arc::clone(&state.readiness);
    unprobed(routes, state).merge(health_routed().with_state(readiness))
}

/// `state`, ready to be shared by the routers serving it: every caller its authentication
/// establishes is recorded on its request's span with the party acting for it (ADR 0101).
fn shared(mut state: ApiState) -> Arc<ApiState> {
    state.authentication = Arc::new(observe::Recorded(state.authentication));
    Arc::new(state)
}

/// `routes` over `state`, with a fallback for a request no route matches and no probes.
fn unprobed(routes: Router<Arc<ApiState>>, state: Arc<ApiState>) -> Router {
    let body_bytes = state.limits.body_bytes;
    routes
        .fallback(no_route)
        .layer(DefaultBodyLimit::max(body_bytes))
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&state),
            overload::bound,
        ))
        // Outermost, so a request the overload layer turns away is measured too.
        .layer(axum::middleware::from_fn(observe::observe))
        .with_state(state)
}

/// The largest body a runner or job route reads, in bytes, where the limit of the settings is
/// lower: a result and its uploads list every file the job produced, and a refused one loses the
/// job (ADR 0055).
const RUNNER_BODY_BYTES: usize = 64 * 1024 * 1024;

/// The routes of [`RUNNER_ROUTES`] and [`JOB_ROUTES`], reading bodies up to
/// [`RUNNER_BODY_BYTES`]. The layer is inner to the limit of the settings and so overrides it.
fn runner_bounded() -> Router<Arc<ApiState>> {
    runner_routed()
        .merge(job_routed())
        .layer(DefaultBodyLimit::max(RUNNER_BODY_BYTES))
}

/// Every route of the whole API but the probes.
fn whole() -> Router<Arc<ApiState>> {
    routed()
        .merge(registry_routed())
        .merge(npm_bounded())
        .merge(runner_bounded())
}

/// The router serving the whole API over `state`: every route of [`ROUTES`], [`REGISTRY_ROUTES`],
/// [`NPM_ROUTES`],
/// [`RUNNER_ROUTES`], [`JOB_ROUTES`] and [`HEALTH_ROUTES`], and a fallback for a request no route
/// matches.
pub fn router(state: ApiState) -> Router {
    serve(whole(), shared(state))
}

/// The router of the user and agent API: every route of [`ROUTES`], [`REGISTRY_ROUTES`],
/// [`NPM_ROUTES`] and
/// [`HEALTH_ROUTES`], and a fallback for a request no route matches, which `/v1/runner/` and
/// `/v1/job/` are.
pub fn api_router(state: ApiState) -> Router {
    serve(
        routed().merge(registry_routed()).merge(npm_bounded()),
        shared(state),
    )
}

/// The router of the runner API and the job API: every route of [`RUNNER_ROUTES`], [`JOB_ROUTES`]
/// and [`HEALTH_ROUTES`], and a fallback for a request no route matches.
pub fn runner_router(state: ApiState) -> Router {
    serve(runner_bounded(), shared(state))
}

/// A process's router and the router of the runner API over SPIFFE mTLS, sharing one state and
/// so one set of limits (issue #436).
pub struct WithRunnerMtls {
    /// The router of the process's listener.
    pub router: Router,
    /// Every route of [`RUNNER_ROUTES`], and a fallback for a request no route matches, which
    /// `/v1/job/` and the probes are. The composition site serves it on the mTLS listener alone,
    /// and marks every request with the [`Workload`] its client certificate names: a runner route
    /// answers that workload, and takes no bearer token.
    pub runner_mtls: Router,
}

/// [`router`] and the runner API over SPIFFE mTLS, over one `state`.
pub fn router_with_runner_mtls(state: ApiState) -> WithRunnerMtls {
    let state = shared(state);
    WithRunnerMtls {
        router: serve(whole(), Arc::clone(&state)),
        runner_mtls: runner_mtls(state),
    }
}

/// [`runner_router`] and the runner API over SPIFFE mTLS, over one `state`.
pub fn runner_router_with_runner_mtls(state: ApiState) -> WithRunnerMtls {
    let state = shared(state);
    WithRunnerMtls {
        router: serve(runner_bounded(), Arc::clone(&state)),
        runner_mtls: runner_mtls(state),
    }
}

/// The runner API over SPIFFE mTLS over `state`.
fn runner_mtls(state: Arc<ApiState>) -> Router {
    unprobed(
        runner_routed().layer(DefaultBodyLimit::max(RUNNER_BODY_BYTES)),
        state,
    )
}

/// The router of a process that serves only the probes of [`HEALTH_ROUTES`] over `readiness`,
/// with a fallback for a request no route matches.
pub fn health_router(readiness: Arc<dyn Readiness>) -> Router {
    health_routed().fallback(no_route).with_state(readiness)
}

/// The router of `/metrics` over `scrape`, to merge into the router a process serves: it is
/// outside `/v1`, needs no token and is not itself observed (ADR 0056).
pub fn metrics_router(scrape: Arc<dyn Scrape>) -> Router {
    metrics_routed().with_state(scrape)
}

/// The router of `/.well-known/jwks.json` over `signer`, to merge into the router of a role that
/// publishes the keys its tokens are verified with: it is outside `/v1` and needs no token
/// (ADR 0068).
pub fn jwks_router(signer: Arc<dyn Signer>) -> Router {
    jwks_routed().with_state(signer)
}

/// The router of `/registry/jwks.json` over the registry tokens' `signer`, to merge into the
/// router of a role that issues them: the image registry reads the keys it verifies them with
/// there, inside the cluster. It is outside `/v1`, needs no token, and no public route names it
/// (ADR 0068).
pub fn registry_jwks_router(signer: Arc<dyn Signer>) -> Router {
    registry_jwks_routed().with_state(signer)
}

/// The router of the job identity token's keys and its OpenID discovery document over `keys`, to
/// merge into the router of a role that publishes them: outside `/v1`, needing no token, and
/// served only where a key signs job identity tokens (ADR 0122).
pub fn job_keys_router(keys: JobKeys) -> Router {
    job_keys_routed().with_state(keys)
}
