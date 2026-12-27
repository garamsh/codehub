//! The HTTP API served in process over the memory adapters and the S3 object store, and users that
//! run the built `ch` against it with a state file of their own.
//!
//! Every helper panics when something is not as expected, as a failed assertion does.

use std::num::{NonZeroU32, NonZeroUsize};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::middleware::{self, Next};
use axum::response::Response;

use adapter_http::{
    AcceptRate, Admission, ApiState, InFlight, Limits, Pause, RunnerSettings,
    registration_body_bytes,
};
use adapter_oidc::OidcIdentityVerification;
use adapter_s3::{S3ObjectStore, Timeouts};
use app::domain::checks::check::{CheckDefinition, Command, Timeout};
use app::domain::checks::revert::Revert;
use app::domain::organisation::actor::{Act, ActEntry};
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::organisation::principal::Identity;
use app::domain::store::address::Address;
use app::port::driven::checks::check_planning::CheckPlanning;
use app::port::driven::ledger::changeset_log::ChangesetLog;
use app::port::driven::organisation::identity_verification::IdentityVerification;
use app::port::driven::organisation::membership::{Access, Role};
use app::port::driven::organisation::rate_allowance::BucketShape;
use app::port::driven::organisation::repository_directory::RepositoryDirectory;
use app::port::driving::organisation::authentication::Authentication;
use app::port::driving::organisation::members::Members;
use app::port::driving::store::file_refusal::DEFAULT_MAX_FILE_SIZE;
use app::use_case::assembly::check_follower;
use app::use_case::checks::check_follower::{CheckFollower, Pass};
use app::use_case::store::large_files::LargeFileNaming;
use app::use_case::store::upload::UploadPorts;
use serde_json::json;
use test_support::contract::{At, Deployment, RealTime};
use test_support::{MemoryDeployment, Taught};

pub use test_support::{ChUser, Run, env, unique};

/// The largest upload the server grants: room for the largest chunk (ADR 0082).
const MAX_UPLOAD_SIZE: u64 = 8 * 1024 * 1024;

/// How long the server holds a claim that finds no job.
const HOLD: Duration = Duration::from_millis(300);

/// The adapters of one server, but for its object store, which is the S3 one.
type Stores = MemoryDeployment<Taught>;

/// A user of `ch`: a configuration directory of its own, and so a state file of its own.
pub struct User(ChUser);

impl Deref for User {
    type Target = ChUser;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl User {
    /// A user who has not logged in.
    ///
    /// # Panics
    ///
    /// Panics when the directory cannot be created.
    #[must_use]
    pub fn logged_out() -> Self {
        Self(ChUser::new(
            Path::new(env!("CARGO_BIN_EXE_ch")),
            Path::new(env!("CARGO_TARGET_TMPDIR")),
            "ch-config",
        ))
    }
}

/// A server over fresh adapters.
pub struct Server {
    url: String,
    stores: Arc<Stores>,
    uploads: Uploads,
    requests: Requests,
    following: Following,
}

/// The addresses upload grants were asked for.
type Uploads = Arc<Mutex<Vec<String>>>;

/// The requests of the user API's uploads, each as its method and its path from `/uploads` on, in
/// the order they came.
type Requests = Arc<Mutex<Vec<String>>>;

/// Serves the API on a port of `127.0.0.1` for as long as the test runs.
///
/// # Panics
///
/// Panics when the S3 variables are not set, or the socket cannot be bound.
pub async fn serve() -> Server {
    let stores = Arc::new(Stores::default());
    let identity = stores.identity.clone();
    bind(stores, identity, objects()).await
}

/// Serves the API as [`serve`] does, but with the grants it answers its users signed with the
/// public keys of `dev/test.env`, which may only get `objects/*` and put `incoming/*` of the bucket
/// (issue #606); its own requests keep the store's own keys.
///
/// # Panics
///
/// Panics when the S3 variables are not set, or the socket cannot be bound.
pub async fn serve_with_public_keys() -> Server {
    let stores = Arc::new(Stores::default());
    let identity = stores.identity.clone();
    let objects = objects()
        .with_public_endpoint(&env("CODEHUB_TEST_S3_ENDPOINT"))
        .unwrap()
        .with_public_credentials(
            &env("CODEHUB_TEST_S3_PUBLIC_ACCESS_KEY"),
            &env("CODEHUB_TEST_S3_PUBLIC_SECRET_KEY"),
        )
        .unwrap();
    bind(stores, identity, objects).await
}

/// Serves the API as [`serve`] does, but verifying credentials with the real OIDC adapter against
/// the test Keycloak, for the audience `codehub`.
///
/// # Panics
///
/// Panics when the Keycloak or S3 variables are not set, or the socket cannot be bound.
pub async fn serve_oidc() -> Server {
    let oidc = Arc::new(
        OidcIdentityVerification::new(
            &env("CODEHUB_TEST_KEYCLOAK_ISSUER"),
            "codehub",
            Duration::from_secs(1),
            Duration::from_secs(10),
        )
        .unwrap(),
    );
    bind(Arc::default(), oidc, objects()).await
}

fn objects() -> S3ObjectStore {
    S3ObjectStore::new(
        &env("CODEHUB_TEST_S3_ENDPOINT"),
        &env("CODEHUB_TEST_S3_REGION"),
        &env("CODEHUB_TEST_S3_BUCKET"),
        &env("CODEHUB_TEST_S3_ACCESS_KEY"),
        &env("CODEHUB_TEST_S3_SECRET_KEY"),
        MAX_UPLOAD_SIZE,
        Timeouts {
            connect: Duration::from_secs(5),
            read: Duration::from_secs(10),
        },
    )
    .unwrap()
}

async fn bind(
    stores: Arc<Stores>,
    identity: Arc<dyn IdentityVerification>,
    objects: S3ObjectStore,
) -> Server {
    let mut assembly = stores.assembly();
    let objects = Arc::new(objects);
    assembly.objects = objects.clone();
    assembly.incoming = objects.clone();
    // The `worker`'s naming of large files, which a server deployed beside a worker has.
    let naming = LargeFileNaming {
        ports: UploadPorts {
            incoming: objects.clone(),
            objects,
            marks: assembly.marks.clone(),
            holds: assembly.holds.clone(),
        },
        environment: Arc::new(RealTime),
    };
    tokio::spawn(async move {
        loop {
            if !naming.step().await.unwrap_or(false) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    });
    assembly.identity = identity;
    assembly.max_upload_size = MAX_UPLOAD_SIZE;
    // Over the assembly the server runs on, whose object store holds what lands.
    let following = Following {
        follower: Arc::new(check_follower(
            assembly.post_land_checks_adapters(),
            assembly.marks.clone(),
            assembly.attempts.clone(),
            Arc::new(At(0)),
        )),
        stalled: Arc::new(AtomicBool::new(false)),
    };
    let router = adapter_http::router(ApiState {
        authentication: Arc::new(assembly.authentication()),
        repositories: Arc::new(assembly.repositories()),
        repository_list: Arc::new(assembly.repository_list()),
        members: Arc::new(assembly.members()),
        source_control: Arc::new(assembly.source_control()),
        runners: Arc::new(assembly.runners()),
        jobs: Arc::new(assembly.jobs()),
        job_api: Arc::new(assembly.jobs().with_secrets(stores.vault())),
        checks: Arc::new(assembly.checks()),
        runs: Arc::new(assembly.runs()),
        secrets: Arc::new(assembly.secrets(stores.vault())),
        registry_token: None,
        settings: RunnerSettings {
            hold: HOLD,
            retry_interval: Duration::from_millis(50),
            heartbeat_interval: Duration::from_secs(10),
            pause,
            bearer: true,
        },
        readiness: Arc::new(()),
        limits: Limits {
            accepts: AcceptRate::new(NonZeroU32::MAX, NonZeroU32::MAX),
            rate: Admission::per_process(BucketShape {
                per_second: NonZeroU32::MIN.saturating_add(999),
                burst: NonZeroU32::MIN.saturating_add(999),
            }),
            in_flight: InFlight::new(NonZeroUsize::MIN.saturating_add(9_999)),
            request_timeout: Duration::from_secs(60),
            body_bytes: 1 << 20,
            registrations: InFlight::new(NonZeroUsize::MIN),
            registration_bytes: registration_body_bytes(DEFAULT_MAX_FILE_SIZE),
        },
        npm: None,
        public_url: None,
    });
    let router = router.layer(middleware::from_fn_with_state(following.clone(), follow));
    let uploads = Uploads::default();
    let router = router.layer(middleware::from_fn_with_state(uploads.clone(), record));
    let requests = Requests::default();
    let router = router.layer(middleware::from_fn_with_state(requests.clone(), seen));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Server {
        url,
        stores,
        uploads,
        requests,
        following,
    }
}

/// The planning of what lands, which [`Server::stall`] stops.
#[derive(Clone)]
struct Following {
    follower: Arc<CheckFollower<At>>,
    stalled: Arc<AtomicBool>,
}

impl Following {
    /// Plans everything that has landed, as the `worker` of a deployment does.
    async fn plan(&self) {
        while matches!(self.follower.pass().await, Pass::Planned | Pass::Failed) {}
    }
}

/// Plans the checks of what a request moved `main` to before it is answered, as the `worker` of a
/// deployment does shortly after.
async fn follow(State(following): State<Following>, request: Request, next: Next) -> Response {
    let landing = request.uri().path().ends_with("/land");
    let response = next.run(request).await;
    if landing && response.status().is_success() && !following.stalled.load(Ordering::SeqCst) {
        following.plan().await;
    }
    response
}

async fn seen(State(requests): State<Requests>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if let Some(at) = path
        .find("/uploads")
        .filter(|_| path.starts_with("/v1/orgs/"))
    {
        let seen = format!("{} {}", request.method(), &path[at..]);
        requests.lock().unwrap().push(seen);
    }
    next.run(request).await
}

async fn record(State(uploads): State<Uploads>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if !(path.starts_with("/v1/orgs/") && path.ends_with("/uploads")) {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    let request: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    for content in request["contents"].as_array().unwrap() {
        let address = content["address"].as_str().unwrap().to_owned();
        uploads.lock().unwrap().push(address);
    }
    next.run(Request::from_parts(parts, bytes.into())).await
}

fn pause(duration: Duration) -> Pause {
    Box::pin(tokio::time::sleep(duration))
}

impl Server {
    /// From now on what lands is not planned, as while no `worker` runs.
    pub fn stall(&self) {
        self.following.stalled.store(true, Ordering::SeqCst);
    }

    /// Plans what has landed and is not planned yet.
    pub async fn catch_up(&self) {
        self.following.plan().await;
    }

    /// The issuer the server's users have.
    pub const ISSUER: &'static str = "https://id.test";

    /// The server's base URL.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The addresses upload grants were asked for over the user API since the last call.
    ///
    /// # Panics
    ///
    /// Panics when a request of the server panicked while recording.
    #[must_use]
    pub fn take_uploads(&self) -> Vec<String> {
        std::mem::take(&mut self.uploads.lock().unwrap())
    }

    /// The requests of the user API's uploads since the last call, each as its method and path
    /// with the repository's part left out (`POST /uploads/accept`), in the order they came.
    ///
    /// # Panics
    ///
    /// Panics when a request of the server panicked while recording.
    #[must_use]
    pub fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut self.requests.lock().unwrap())
    }

    /// A user named `name` whose credential the server accepts, logged in through a state file
    /// that holds the server's URL and that credential as the token.
    ///
    /// # Panics
    ///
    /// Panics when `name` is not a valid subject or the state file cannot be written.
    #[must_use]
    pub fn user(&self, name: &str) -> User {
        self.user_with_token(&self.token(name))
    }

    /// The credential the server accepts for the principal `name`: an opaque token, which only the
    /// server can tell whom it identifies.
    ///
    /// # Panics
    ///
    /// Panics when `name` is not a valid subject.
    #[must_use]
    pub fn token(&self, name: &str) -> String {
        let token = format!("opaque-{name}");
        self.stores.identity.register(
            &token.parse().unwrap(),
            Identity::new(Self::ISSUER, name).unwrap(),
        );
        token
    }

    /// The credential the server accepts for the bot `bot` acting for the principal `owner`: an
    /// opaque token that identifies `owner` with `bot` as its `act` (ADR 0100, ADR 0101).
    ///
    /// # Panics
    ///
    /// Panics when `owner` or `bot` is not a valid subject.
    #[must_use]
    pub fn bot_token(&self, owner: &str, bot: &str) -> String {
        let token = format!("opaque-{owner}-bot");
        let act = Act::from_entries(
            Self::ISSUER,
            [ActEntry {
                issuer: None,
                subject: bot,
            }],
            None,
            None,
        )
        .unwrap()
        .unwrap();
        self.stores.identity.register_acting(
            &token.parse().unwrap(),
            Identity::new(Self::ISSUER, owner).unwrap(),
            act,
        );
        token
    }

    /// The id of the principal `name`, which authenticating with its credential gives it where it
    /// has none, as `ch login` prints it.
    ///
    /// # Panics
    ///
    /// Panics when `name` is not a valid subject.
    pub async fn principal_id(&self, name: &str) -> String {
        self.stores
            .assembly()
            .authentication()
            .authenticate(&self.token(name).parse().unwrap())
            .await
            .unwrap()
            .principal()
            .id()
            .to_string()
    }

    /// Makes `name` a member of `<org>/app`'s organisation, by `admin`, with `access` on the
    /// paths under `prefix`.
    ///
    /// # Panics
    ///
    /// Panics when `admin` may not administer the organisation, or a name or prefix is invalid.
    pub async fn grant(&self, admin: &str, org: &str, name: &str, prefix: &str, access: Access) {
        let assembly = self.stores.assembly();
        let caller = assembly
            .authentication()
            .authenticate(&self.token(admin).parse().unwrap())
            .await
            .unwrap();
        let organisation: OrganisationName = org.parse().unwrap();
        let member = assembly
            .authentication()
            .authenticate(&self.token(name).parse().unwrap())
            .await
            .unwrap()
            .principal()
            .id();
        let members = assembly.members();
        members
            .add_member(&caller, &organisation, member, Role::Member)
            .await
            .unwrap();
        members
            .add_grant(
                &caller,
                &organisation,
                member,
                &"app".parse().unwrap(),
                prefix
                    .parse::<app::domain::store::path::Path>()
                    .unwrap()
                    .into(),
                access,
            )
            .await
            .unwrap();
    }

    /// A user whose state file holds `token`, which the server may not accept.
    ///
    /// # Panics
    ///
    /// Panics when the state file cannot be written.
    #[must_use]
    pub fn user_with_token(&self, token: &str) -> User {
        let user = User::logged_out();
        let state = serde_json::json!({"server": self.url, "token": token});
        std::fs::create_dir_all(user.state_file().parent().unwrap()).unwrap();
        std::fs::write(user.state_file(), state.to_string()).unwrap();
        user
    }
}

/// Creates a repository `<org>/app` for `user` under a fresh organisation, selects it and returns
/// the organisation's name.
pub async fn repository(user: &User) -> String {
    let org = unique("org");
    user.ok(&["org", "create", &org]).await;
    user.ok(&["repo", "create", &format!("{org}/app")]).await;
    user.ok(&["use", &format!("{org}/app")]).await;
    org
}

/// Stages `content` at `path` in `draft`.
pub async fn put(user: &User, draft: &str, path: &str, content: &str) {
    user.ok(&["put", path, &file(content.as_bytes()), "--draft", draft])
        .await;
}

/// Writes `bytes` to a file of its own and returns the path.
///
/// # Panics
///
/// Panics when the file cannot be written.
#[must_use]
pub fn file(bytes: &[u8]) -> String {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(unique("ch-file"));
    std::fs::write(&path, bytes).unwrap();
    path.to_str().unwrap().to_owned()
}

impl Server {
    /// The text of a check file that defines `checks`, each a name and whether it blocks, with no
    /// labels, and that the server's definitions read as those checks. A landing whose tree holds
    /// it at `.codehub/checks.toml` queues them.
    ///
    /// # Panics
    ///
    /// Panics when a name is not a valid check name.
    #[must_use]
    pub fn checks_file(&self, checks: &[(&str, bool)]) -> String {
        let text: String = checks
            .iter()
            .map(|(name, blocking)| format!("{name} {blocking}\n"))
            .collect();
        let definitions = checks
            .iter()
            .map(|(name, blocking)| {
                CheckDefinition::new(
                    name.parse().unwrap(),
                    Command::new("true").unwrap(),
                    std::collections::BTreeSet::new(),
                    *blocking,
                    Timeout::new(60).unwrap(),
                )
            })
            .collect();
        self.stores.definitions.teach(&text, Ok(definitions));
        text
    }

    /// From now on reads the check file whose text is `text` as `definitions`, which the memory
    /// definitions do not parse from a format of their own.
    pub fn teach_checks(&self, text: &str, definitions: Vec<CheckDefinition>) {
        self.stores.definitions.teach(text, Ok(definitions));
    }

    /// Creates the repositories `names` in `org` straight in the server's directory.
    ///
    /// # Panics
    ///
    /// Panics when one is not created.
    pub async fn create_repositories(&self, org: &str, names: &[String]) {
        let organisation: OrganisationName = org.parse().unwrap();
        for name in names {
            self.stores
                .directory
                .create_repository(&organisation, &name.parse().unwrap())
                .await
                .unwrap();
        }
    }

    /// The message of the changeset `id` of `<org>/app`, as the server's log holds it.
    ///
    /// # Panics
    ///
    /// Panics when the repository or the changeset is not there.
    pub async fn changeset_message(&self, org: &str, id: &str) -> String {
        let organisation: OrganisationName = org.parse().unwrap();
        let repository: RepositoryName = "app".parse().unwrap();
        let repository = self
            .stores
            .directory
            .find_repository(&organisation, &repository)
            .await
            .unwrap();
        self.stores
            .log
            .get(repository, id.parse().unwrap())
            .await
            .unwrap()
            .message
    }

    /// Records the revert of the first job of `changeset` as failed with `reason`, in place of
    /// what was recorded, which stands in for a revert whose landing failed.
    ///
    /// # Panics
    ///
    /// Panics when the changeset has no job or the queue refuses the record.
    pub async fn record_failed_revert(&self, org: &str, changeset: &str, reason: &str) {
        let organisation: OrganisationName = org.parse().unwrap();
        let repository: RepositoryName = "app".parse().unwrap();
        let id = self
            .stores
            .directory
            .find_repository(&organisation, &repository)
            .await
            .unwrap();
        let jobs = self
            .stores
            .planning
            .of_changeset(id, changeset.parse().unwrap())
            .await
            .unwrap();
        let revert = Revert::Failed {
            reason: reason.to_owned(),
        };
        self.stores
            .planning
            .record_revert(jobs[0].id, revert)
            .await
            .unwrap();
    }

    /// Claims the oldest queued job as the runner holding `token` and ends it with `status`, one of
    /// `passed`, `failed`, `timed_out` and `cancelled`, and `exit_code`.
    ///
    /// # Panics
    ///
    /// Panics when there is no job to claim or the server refuses the result.
    pub async fn finish_job(&self, token: &str, status: &str, exit_code: Option<i32>) {
        let http = reqwest::Client::new();
        let claimed = http
            .post(format!("{}/v1/runner/jobs/claim", self.url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(claimed.status(), 200, "no job to claim");
        let job: serde_json::Value = claimed.json().await.unwrap();
        let id = job["id"].as_u64().unwrap();
        let mut result = json!({"status": status, "output_tail": ""});
        if let Some(code) = exit_code {
            result["exit_code"] = json!(code);
        }
        let reported = http
            .post(format!("{}/v1/runner/jobs/{id}/result", self.url))
            .bearer_auth(token)
            .json(&result)
            .send()
            .await
            .unwrap();
        assert_eq!(reported.status(), 204);
    }
}

/// A change a runner reports a run made.
pub enum Change {
    /// A file the run left with `content`.
    File {
        /// The path in the repository.
        path: String,
        /// The file's bytes.
        content: Vec<u8>,
        /// Whether it is executable.
        executable: bool,
    },
    /// A file the run removed.
    Deleted(String),
}

/// A file a runner reports in a run's output tree.
pub struct Output {
    /// The path in the repository.
    pub path: String,
    /// The file's bytes.
    pub content: Vec<u8>,
    /// Whether it is executable.
    pub executable: bool,
}

/// What a runner reports of a run it held.
pub struct Report {
    /// How the command ended: `exited`, `timed_out`, `cancelled` or `executor_failed`.
    pub outcome: &'static str,
    /// The command's exit code, where it exited.
    pub exit_code: Option<i32>,
    /// What the command wrote to stdout.
    pub stdout: Option<String>,
    /// What the command wrote to stderr.
    pub stderr: Option<String>,
    /// What the command changed.
    pub changes: Vec<Change>,
    /// The files the command left under the run's outputs.
    pub outputs: Vec<Output>,
}

impl Report {
    /// A command that exited with `code` and changed nothing.
    #[must_use]
    pub fn exited(code: i32) -> Self {
        Self {
            outcome: "exited",
            exit_code: Some(code),
            stdout: None,
            stderr: None,
            changes: Vec::new(),
            outputs: Vec::new(),
        }
    }

    /// A run that ended with `outcome` and no exit code.
    #[must_use]
    pub fn stopped(outcome: &'static str) -> Self {
        Self {
            outcome,
            exit_code: None,
            ..Self::exited(0)
        }
    }
}

/// A run's job as a runner holds it.
pub struct Claimed {
    /// The job's, and the run's, identifier.
    pub id: u64,
    runner: String,
    /// The job token of the claim, which the job API takes.
    token: String,
}

impl Server {
    /// Registers `name` as a runner of `admin`'s organisation and returns its credential.
    ///
    /// # Panics
    ///
    /// Panics when the registration fails.
    pub async fn register_runner(&self, admin: &User, name: &str) -> String {
        admin
            .ok(&["runner", "register", &self.principal_id(name).await])
            .await;
        self.token(name)
    }

    /// Claims the next job as the host runner holding `runner`, waiting for one to be queued.
    ///
    /// # Panics
    ///
    /// Panics when no job is offered within a few seconds.
    pub async fn claim_run(&self, runner: &str) -> Claimed {
        let http = reqwest::Client::new();
        for _ in 0..100 {
            let claimed = http
                .post(format!("{}/v1/runner/jobs/claim", self.url))
                .bearer_auth(runner)
                .json(&json!({"executor": "host"}))
                .send()
                .await
                .unwrap();
            if claimed.status() == 200 {
                let job: serde_json::Value = claimed.json().await.unwrap();
                return Claimed {
                    id: job["id"].as_u64().unwrap(),
                    runner: runner.to_owned(),
                    token: job["token"].as_str().unwrap().to_owned(),
                };
            }
        }
        panic!("no run was queued");
    }

    /// Stands in for the job agent of `claimed`: uploads `bytes` over the job API, has the server
    /// accept them (ADR 0113) and returns their address.
    ///
    /// # Panics
    ///
    /// Panics when the server refuses the upload or the object store the bytes.
    pub async fn store(&self, claimed: &Claimed, bytes: &[u8]) -> String {
        let address = Address::of(bytes).to_string();
        let http = reqwest::Client::new();
        let job = format!("{}/v1/job/{}", self.url, claimed.id);
        let granted: serde_json::Value = http
            .post(format!("{job}/uploads"))
            .bearer_auth(&claimed.token)
            .json(&json!({"files": [{"address": address, "size": bytes.len()}]}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let Some(granted) = granted["grants"].as_array().unwrap().first() else {
            return address;
        };
        let grant = &granted["grant"];
        let mut put = http.put(grant["url"].as_str().unwrap());
        for header in grant["headers"].as_array().unwrap() {
            put = put.header(
                header["name"].as_str().unwrap(),
                header["value"].as_str().unwrap(),
            );
        }
        let stored = put.body(bytes.to_vec()).send().await.unwrap();
        assert!(stored.status().is_success(), "{}", stored.status());
        let accepted: serde_json::Value = http
            .post(format!("{job}/uploads/accept"))
            .bearer_auth(&claimed.token)
            .json(&json!({"uploads": [granted["upload"]]}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(accepted["accepted"], json!([granted["upload"]]));
        address
    }

    /// Reports `report` of the run `claimed` to the server, with its objects uploaded by the job
    /// agent: by the runner where it names no outputs, and else by the job agent, which alone
    /// reports the files a run left.
    ///
    /// # Panics
    ///
    /// Panics when the server refuses the report, or a report with outputs did not exit.
    pub async fn report_run(&self, claimed: &Claimed, report: &Report) {
        let stream = |address: Option<String>| address.map(|a| json!({"address": a, "cut": false}));
        let stdout = match &report.stdout {
            Some(text) => Some(self.store(claimed, text.as_bytes()).await),
            None => None,
        };
        let stderr = match &report.stderr {
            Some(text) => Some(self.store(claimed, text.as_bytes()).await),
            None => None,
        };
        let mut changes = Vec::new();
        for change in &report.changes {
            changes.push(match change {
                Change::File {
                    path,
                    content,
                    executable,
                } => json!({
                    "path": path,
                    "kind": if *executable { "executable" } else { "regular" },
                    "address": self.store(claimed, content).await,
                }),
                Change::Deleted(path) => {
                    json!({"path": path, "kind": "deleted", "address": null})
                }
            });
        }
        let mut outputs = Vec::new();
        for output in &report.outputs {
            outputs.push(json!({
                "path": output.path,
                "address": self.store(claimed, &output.content).await,
                "executable": output.executable,
            }));
        }
        let (url, token, body) = if outputs.is_empty() {
            (
                format!("{}/v1/runner/jobs/{}/result", self.url, claimed.id),
                &claimed.runner,
                json!({
                    "outcome": report.outcome,
                    "exit_code": report.exit_code,
                    "stdout": stream(stdout),
                    "stderr": stream(stderr),
                    "objects": {"downloaded": 0, "from_cache": 0},
                    "changes": changes,
                    "refused": [],
                }),
            )
        } else {
            assert_eq!(report.outcome, "exited", "only an exit reports outputs");
            (
                format!("{}/v1/job/{}/result", self.url, claimed.id),
                &claimed.token,
                json!({
                    "end": {"kind": "exited", "code": report.exit_code.unwrap()},
                    "stdout": stream(stdout),
                    "stderr": stream(stderr),
                    "objects": {"downloaded": 0, "from_cache": 0},
                    "outputs": outputs,
                    "caches": [],
                    "changes": changes,
                    "refused": [],
                }),
            )
        };
        let reported = reqwest::Client::new()
            .post(url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(reported.status(), 204, "{}", reported.text().await.unwrap());
    }

    /// The version of `token`'s workspace `draft` of `org/app`, which grows each time its changes
    /// are recorded.
    ///
    /// # Panics
    ///
    /// Panics when the workspace cannot be read.
    pub async fn workspace_version(&self, token: &str, org: &str, draft: &str) -> u64 {
        let workspace: serde_json::Value = reqwest::Client::new()
            .get(format!(
                "{}/v1/orgs/{org}/repos/app/drafts/{draft}",
                self.url
            ))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        workspace["version"].as_u64().unwrap()
    }

    /// The workspace `draft` of `org/app` as the server answers it, as JSON text.
    ///
    /// # Panics
    ///
    /// Panics when the workspace cannot be read.
    pub async fn workspace_json(&self, token: &str, org: &str, draft: &str) -> String {
        reqwest::Client::new()
            .get(format!(
                "{}/v1/orgs/{org}/repos/app/drafts/{draft}",
                self.url
            ))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    }
}
