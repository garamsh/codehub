//! The router over the in-memory adapters, and a client that sends it requests in process.
//!
//! Every helper panics when a reply is not the one expected, as a failed assertion does.

use adapter_http::{
    AcceptRate, Admission, ApiState, InFlight, Limits, NpmRegistry, Pause, Publishing, Readiness,
    RunnerSettings, registration_body_bytes,
};
use adapter_memory::{MemoryIdentityTokenIssuance, MemoryRegistryTokenIssuance};
use app::port::driving::store::file_refusal::DEFAULT_MAX_FILE_SIZE;
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::Arc;
use std::time::Duration;

use app::domain::checks::check::{CheckDefinition, Command, Timeout};
use app::domain::checks::job::JobId;
use app::domain::checks::revert::Revert;
use app::domain::organisation::actor::{Act, ActEntry};
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::organisation::principal::Identity;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::upload::UploadId;
use app::port::driven::checks::check_planning::CheckPlanning;
use app::port::driven::organisation::rate_allowance::BucketShape;
use app::port::driven::organisation::repository_directory::RepositoryDirectory;
use app::port::driven::store::object_store::ObjectStore;
use app::port::driving::organisation::authentication::Authentication;
use app::port::driving::organisation::repositories::Repositories;
use app::use_case::assembly::Assembly;
use app::use_case::checks::jobs::IdentityTokens;
use app::use_case::organisation::administration::Administration;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use test_support::contract::{Deployment, NPM_URL};
use test_support::{MemoryDeployment, Taught};
use tower::ServiceExt;

/// The registry the fixture issues tokens for.
pub const REGISTRY_SERVICE: &str = "registry.test";

/// The time the fixture's registry tokens are issued at, in seconds since the epoch.
pub const NOW: i64 = 1_700_000_000;

/// How long the fixture holds a claim that finds no job.
pub const HOLD: Duration = Duration::from_millis(300);

/// What the router answered.
pub struct Reply {
    /// The status code.
    pub status: StatusCode,
    /// The `Content-Type` header, empty where absent.
    pub content_type: String,
    /// The `Retry-After` header, empty where absent.
    pub retry_after: String,
    /// The `Cache-Control` header, empty where absent.
    pub cache_control: String,
    /// The JSON body, `null` where empty.
    pub body: Value,
}

/// A router over fresh in-memory adapters.
pub struct Api {
    /// The adapters behind the router.
    pub stores: Arc<MemoryDeployment<Taught>>,
    router: Router,
}

/// The driving ports over `stores`, with members administered as `administration` says.
fn assembly(stores: &MemoryDeployment<Taught>, administration: Administration) -> Assembly {
    let mut assembly = stores.assembly();
    assembly.administration = administration;
    assembly
}

/// The state over `stores`, with members administered as `administration` says and every
/// dependency answering.
pub fn state(stores: &MemoryDeployment<Taught>, administration: Administration) -> ApiState {
    let assembly = assembly(stores, administration);
    let vault = stores.vault();
    ApiState {
        authentication: Arc::new(assembly.authentication()),
        repositories: Arc::new(assembly.repositories()),
        repository_list: Arc::new(assembly.repository_list()),
        members: Arc::new(assembly.members()),
        source_control: Arc::new(assembly.source_control()),
        runners: Arc::new(assembly.runners()),
        jobs: Arc::new(assembly.jobs()),
        job_api: Arc::new(assembly.jobs().with_secrets(vault.clone())),
        checks: Arc::new(assembly.checks()),
        runs: Arc::new(assembly.runs()),
        secrets: Arc::new(assembly.secrets(vault)),
        registry_token: Some(Arc::new(assembly.registry_token(
            Arc::new(MemoryRegistryTokenIssuance::default()),
            REGISTRY_SERVICE.to_owned(),
            || NOW,
        ))),
        settings: settings(),
        readiness: Arc::new(()),
        limits: limits(),
        npm: Some(Arc::new(NpmRegistry {
            packages: Arc::new(stores.npm()),
            public_url: NPM_URL.to_owned(),
            publish_limit: NPM_PUBLISH_LIMIT,
            publishing: Publishing::new(NPM_PUBLISH_CONCURRENCY),
        })),
        public_url: Some(NPM_URL.to_owned()),
    }
}

/// The largest publication the fixture's npm registries read, in bytes.
pub const NPM_PUBLISH_LIMIT: usize = 4 << 20;

/// The publications the test router reads at once.
pub const NPM_PUBLISH_CONCURRENCY: NonZeroUsize = NonZeroUsize::MIN.saturating_add(1);

/// Limits no test but the ones of the limits reaches: a thousand requests a second a principal,
/// ten thousand in flight, a minute a request and a mebibyte a body.
pub fn limits() -> Limits {
    Limits {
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
    }
}

/// The router over `stores`, with members administered as `administration` says.
pub fn router(stores: &MemoryDeployment<Taught>, administration: Administration) -> Router {
    adapter_http::router(state(stores, administration))
}

/// The router over `stores` under `limits`, with `authentication` identifying callers in place of
/// the fixture's.
pub fn router_limited(
    stores: &MemoryDeployment<Taught>,
    authentication: Arc<dyn Authentication>,
    limits: Limits,
) -> Router {
    adapter_http::router(ApiState {
        authentication,
        limits,
        ..state(stores, Administration::BuiltIn)
    })
}

/// The router over `stores`, with the repositories port replaced by `repositories`.
pub fn router_with(
    stores: &MemoryDeployment<Taught>,
    administration: Administration,
    repositories: Arc<dyn Repositories>,
) -> Router {
    adapter_http::router(ApiState {
        repositories,
        ..state(stores, administration)
    })
}

/// The router over `stores` whose readiness probe is `readiness`.
pub fn router_ready(stores: &MemoryDeployment<Taught>, readiness: Arc<dyn Readiness>) -> Router {
    adapter_http::router(ApiState {
        readiness,
        ..state(stores, Administration::BuiltIn)
    })
}

fn pause(duration: Duration) -> Pause {
    Box::pin(tokio::time::sleep(duration))
}

fn settings() -> RunnerSettings {
    RunnerSettings {
        hold: HOLD,
        retry_interval: Duration::from_millis(50),
        heartbeat_interval: Duration::from_secs(10),
        pause,
        bearer: true,
    }
}

impl Default for Api {
    fn default() -> Self {
        let stores = Arc::default();
        Self {
            router: router(&stores, Administration::BuiltIn),
            stores,
        }
    }
}

impl Api {
    /// A router over fresh in-memory adapters.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A router over fresh in-memory adapters whose job API issues identity tokens through
    /// `issuance`, for the audience `audience` and 300 seconds.
    #[must_use]
    pub fn issuing_identity_tokens(
        issuance: Arc<MemoryIdentityTokenIssuance>,
        audience: &str,
    ) -> Self {
        let stores: Arc<MemoryDeployment<Taught>> = Arc::default();
        let base = state(&stores, Administration::BuiltIn);
        let tokens = IdentityTokens {
            issuance,
            audience: audience.to_owned(),
            lifetime: 300,
        };
        let job_api = assembly(&stores, Administration::BuiltIn)
            .jobs()
            .with_secrets(stores.vault())
            .with_identity_tokens(tokens);
        Self {
            router: adapter_http::router(ApiState {
                job_api: Arc::new(job_api),
                ..base
            }),
            stores,
        }
    }

    /// The bearer token the fixture registers for the principal `name`.
    ///
    /// # Panics
    ///
    /// Panics when `name` is not a valid principal subject.
    #[must_use]
    pub fn token(&self, name: &str) -> String {
        let token = format!("token-{name}");
        self.stores
            .identity
            .register(&token.parse().unwrap(), Self::identity(name));
        token
    }

    /// The bearer token of the bot `bot` acting for the principal `owner`: `owner` its `sub`
    /// and `bot` its `act`, as the login module issues a bot's token (ADR 0100).
    ///
    /// # Panics
    ///
    /// Panics when `owner` or `bot` is not a valid subject.
    #[must_use]
    pub fn bot_token(&self, owner: &str, bot: &str) -> String {
        let token = format!("token-{owner}-bot");
        let act = Act::from_entries(
            "https://id.test",
            [ActEntry {
                issuer: None,
                subject: bot,
            }],
            None,
            None,
        )
        .unwrap()
        .unwrap();
        self.stores
            .identity
            .register_acting(&token.parse().unwrap(), Self::identity(owner), act);
        token
    }

    /// The identity the fixture names `name`.
    ///
    /// # Panics
    ///
    /// Panics when `name` is not a valid principal subject.
    #[must_use]
    pub fn identity(name: &str) -> Identity {
        Identity::new("https://id.test", name).unwrap()
    }

    /// The id of the principal `name`, as `GET /v1/principal` answers it for `name`'s token,
    /// which gives the principal an id where it has none.
    ///
    /// # Panics
    ///
    /// Panics when the server does not answer the id.
    pub async fn principal_id(&self, name: &str) -> String {
        let token = self.token(name);
        let reply = self.get("/v1/principal", &token).await;
        reply.body["id"].as_str().unwrap().to_owned()
    }

    /// Sends one request; `token` is its bearer token and `body` its JSON body.
    pub async fn send(
        &self,
        method: Method,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Reply {
        send(self.router.clone(), method, uri, token, body).await
    }

    /// The router the fixture sends to, for a request it builds itself.
    pub fn router(&self) -> Router {
        self.router.clone()
    }

    /// Sends a `GET` with `token`.
    pub async fn get(&self, uri: &str, token: &str) -> Reply {
        self.send(Method::GET, uri, Some(token), None).await
    }

    /// Sends a `POST` with `token` and a JSON `body`.
    pub async fn post(&self, uri: &str, token: &str, body: Value) -> Reply {
        self.send(Method::POST, uri, Some(token), Some(body)).await
    }

    /// Sends a `PUT` with `token` and a JSON `body`.
    pub async fn put(&self, uri: &str, token: &str, body: Value) -> Reply {
        self.send(Method::PUT, uri, Some(token), Some(body)).await
    }

    /// Creates the organisation `org` for `token`'s principal, and its repository `app`.
    ///
    /// # Panics
    ///
    /// Panics when either is not created.
    pub async fn repository(&self, token: &str, org: &str) {
        let created = self.post("/v1/orgs", token, json!({"name": org})).await;
        assert_eq!(created.status, StatusCode::CREATED);
        let created = self
            .post(
                &format!("/v1/orgs/{org}/repos"),
                token,
                json!({"name": "app"}),
            )
            .await;
        assert_eq!(created.status, StatusCode::CREATED);
    }

    /// The identifier of `org`/`app`, which stands in for the object store's side of a grant.
    ///
    /// # Panics
    ///
    /// Panics when `org`/`app` does not exist.
    pub async fn repository_id(&self, org: &str) -> RepositoryId {
        let org: OrganisationName = org.parse().unwrap();
        let name: RepositoryName = "app".parse().unwrap();
        self.stores
            .directory
            .find_repository(&org, &name)
            .await
            .unwrap()
    }

    /// Stands in for the client of an upload for `token`'s draft `draft`: asks for a grant, checks
    /// it is for a `PUT` of `content`'s address at a key of its own, puts the bytes there and has
    /// the server accept them (ADR 0113). Content the draft holds already is granted nothing.
    ///
    /// # Panics
    ///
    /// Panics when the grant or the acceptance is not as expected.
    pub async fn upload(&self, token: &str, org: &str, draft: &str, content: &str) -> String {
        let address = Address::of(content.as_bytes()).to_string();
        let reply = self
            .post(
                &format!("/v1/orgs/{org}/repos/app/uploads"),
                token,
                json!({"draft": draft, "contents": [{"address": address, "size": content.len()}]}),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
        if reply.body["held"] == json!([address]) {
            return address;
        }
        let granted = &reply.body["grants"][0];
        assert_eq!(granted["address"], address.as_str());
        assert_eq!(granted["grant"]["method"], "PUT");
        let upload: UploadId = granted["upload"].as_str().unwrap().parse().unwrap();
        assert!(
            granted["grant"]["url"]
                .as_str()
                .unwrap()
                .ends_with(&upload.to_string())
        );
        let id = self.repository_id(org).await;
        self.stores
            .objects
            .arrive(id, upload, content.as_bytes().to_vec());
        let accepted = self
            .post(
                &format!("/v1/orgs/{org}/repos/app/uploads/accept"),
                token,
                json!({"draft": draft, "uploads": [upload.to_string()]}),
            )
            .await;
        assert_eq!(accepted.status, StatusCode::OK, "{:?}", accepted.body);
        assert_eq!(
            accepted.body,
            json!({"accepted": [upload.to_string()], "missing": []})
        );
        address
    }

    /// Stands in for the job agent of job or run `job`, holding its job token `token`: asks the
    /// job API for a grant of `content`, puts the bytes where it leads and has the server accept
    /// them (ADR 0113). Content the job holds or was sent is granted nothing.
    ///
    /// # Panics
    ///
    /// Panics when the grant or the acceptance is not as expected.
    pub async fn upload_for_job(&self, token: &str, org: &str, job: u64, content: &str) -> String {
        let address = Address::of(content.as_bytes()).to_string();
        let reply = self
            .post(
                &format!("/v1/job/{job}/uploads"),
                token,
                json!({"files": [{"address": address, "size": content.len()}]}),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.body);
        if reply.body["held"] == json!([address]) {
            return address;
        }
        let granted = &reply.body["grants"][0];
        assert_eq!(granted["address"], address.as_str());
        let upload: UploadId = granted["upload"].as_str().unwrap().parse().unwrap();
        let id = self.repository_id(org).await;
        self.stores
            .objects
            .arrive(id, upload, content.as_bytes().to_vec());
        let accepted = self
            .post(
                &format!("/v1/job/{job}/uploads/accept"),
                token,
                json!({"uploads": [upload.to_string()]}),
            )
            .await;
        assert_eq!(accepted.status, StatusCode::OK, "{:?}", accepted.body);
        assert_eq!(
            accepted.body,
            json!({"accepted": [upload.to_string()], "missing": []})
        );
        address
    }

    /// Uploads `content` and stages it at `path` in `token`'s draft `draft`.
    ///
    /// # Panics
    ///
    /// Panics when the upload or the staging fails.
    pub async fn stage(&self, token: &str, org: &str, draft: &str, path: &str, content: &str) {
        let address = self.upload(token, org, draft, content).await;
        let reply = self
            .put(
                &format!("/v1/orgs/{org}/repos/app/drafts/{draft}/files/{path}"),
                token,
                json!({"kind": "regular", "content": address}),
            )
            .await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT);
    }

    /// Lands `token`'s draft `draft`.
    pub async fn land(&self, token: &str, org: &str, draft: &str) -> Reply {
        let landed = self
            .post(
                &format!("/v1/orgs/{org}/repos/app/drafts/{draft}/land"),
                token,
                json!({"message": "land"}),
            )
            .await;
        self.stores.follow().await;
        landed
    }

    /// The text of a check file that defines `checks`, each a blocking check with a name and the
    /// labels it requires, and that the fixture's definitions read as those checks. A landing
    /// whose tree holds it at `.codehub/checks.toml` queues them.
    ///
    /// # Panics
    ///
    /// Panics when a name or a label is not valid.
    #[must_use]
    pub fn checks_file(&self, checks: &[(&str, &[&str])]) -> String {
        let text: String = checks
            .iter()
            .map(|(name, labels)| format!("{name} {}\n", labels.join(" ")))
            .collect();
        let definitions = checks
            .iter()
            .map(|(name, labels)| {
                CheckDefinition::new(
                    name.parse().unwrap(),
                    Command::new("true").unwrap(),
                    labels.iter().map(|label| label.parse().unwrap()).collect(),
                    true,
                    Timeout::new(60).unwrap(),
                )
            })
            .collect();
        self.stores.definitions.teach(&text, Ok(definitions));
        text
    }

    /// Records the revert of job `job` as failed with `reason`, in place of what was recorded,
    /// which stands in for a revert whose landing failed.
    ///
    /// # Panics
    ///
    /// Panics when the queue refuses the record.
    pub async fn record_failed_revert(&self, job: u64, reason: &str) {
        let revert = Revert::Failed {
            reason: reason.to_owned(),
        };
        self.stores
            .planning
            .record_revert(JobId::new(job), revert)
            .await
            .unwrap();
    }

    /// Follows a download grant: the bytes the object store holds at the address the grant names.
    ///
    /// # Panics
    ///
    /// Panics when the grant is not a `GET` to an address the store holds.
    pub async fn download(&self, org: &str, grant: &Value) -> String {
        assert_eq!(grant["method"], "GET");
        let url = grant["url"].as_str().unwrap();
        let address: Address = url.rsplit('/').next().unwrap().parse().unwrap();
        let id = self.repository_id(org).await;
        String::from_utf8(self.stores.objects.get(id, address).await.unwrap()).unwrap()
    }
}

/// Sends one request to `router`.
///
/// # Panics
///
/// Panics when the router fails or answers with a body that is not JSON.
pub async fn send(
    router: Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> Reply {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
    let response = router.oneshot(request.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .map(|value| value.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .map(|value| value.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let cache_control = response
        .headers()
        .get(header::CACHE_CONTROL)
        .map(|value| value.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    Reply {
        status,
        content_type,
        retry_after,
        cache_control,
        body,
    }
}
