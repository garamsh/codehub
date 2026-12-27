//! The HTTP API of codehub, and the presigned URLs it hands out, as one agent calls them. Every
//! call answers the HTTP status it ended with, or 0 where no answer came.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{PoisonError, RwLock};
use std::time::Duration;

use reqwest::{Client, RequestBuilder, Response};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

/// The longest one request may take, answer included. It is above the server's own bound on a
/// request (60 s), so the server answers first and the harness never waits on a connection that
/// is gone, such as one to a pod that was deleted.
const REQUEST_BOUND: Duration = Duration::from_secs(90);

/// The status an operation ended with; 0 where no answer came at all.
pub type Status = u16;

/// Whether `status` is a success.
pub const fn succeeded(status: Status) -> bool {
    matches!(status, 200..=299)
}

/// A client whose every request is bounded; every request of the harness goes through one.
pub fn client() -> Client {
    bounded(REQUEST_BOUND)
}

/// A client whose every request ends within `bound`.
fn bounded(bound: Duration) -> Client {
    Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(bound)
        .build()
        .unwrap_or_default()
}

/// The client every agent shares, and the count of requests made to the API.
pub struct Api {
    http: Client,
    requests: AtomicU64,
}

impl Default for Api {
    fn default() -> Self {
        Self::new()
    }
}

impl Api {
    /// A client with a connection pool of its own.
    pub fn new() -> Self {
        Self {
            http: client(),
            requests: AtomicU64::new(0),
        }
    }

    /// How many requests have been made to the API, the transfers to the object store apart.
    pub fn requests(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }

    /// The API of the repository `repository` of the organisation `organisation` at `base`,
    /// called with `token`.
    pub fn session<'a>(
        &'a self,
        base: &'a str,
        token: impl Into<Token<'a>>,
        organisation: &'a str,
        repository: &'a str,
    ) -> Session<'a> {
        Session {
            api: self,
            base,
            token: token.into(),
            organisation,
            repository,
        }
    }
}

/// A header a presigned URL is used with.
#[derive(Deserialize)]
pub struct Header {
    name: String,
    value: String,
}

/// A presigned URL of the object store, as the API hands it out.
#[derive(Deserialize)]
pub struct Grant {
    url: String,
    method: String,
    headers: Vec<Header>,
}

#[derive(Deserialize)]
struct File {
    download: Grant,
}

/// What a draft is told of the content it asked to upload (ADR 0113).
#[derive(Deserialize)]
struct UploadGrants {
    grants: Vec<UploadGrant>,
}

#[derive(Deserialize)]
struct UploadGrant {
    upload: String,
    grant: Grant,
}

#[derive(Deserialize)]
struct UploadAcceptance {
    accepted: Vec<String>,
}

#[derive(Deserialize)]
struct Problem {
    detail: String,
}

/// Whether the `detail` of a 409 says the compare-and-swap on `main` was lost: the draft is intact
/// and landing it again rebases it onto the new `main`. The other 409s (a conflict, or a base not
/// on `main`) need new work.
fn is_lost_swap(detail: &str) -> bool {
    detail.starts_with("main moved")
}

/// How a landing ended.
pub struct Landing {
    /// The HTTP status; 0 where no answer came.
    pub status: Status,
    /// A 409 that says `main` moved while landing.
    pub lost_swap: bool,
    /// The changeset the landing was acknowledged with; none where it was not.
    pub changeset: Option<String>,
}

#[derive(Deserialize)]
struct Landed {
    changeset: String,
}

/// One version of a file, as `history` lists it.
#[derive(Deserialize)]
pub struct Version {
    /// The changeset that made the version.
    pub changeset: String,
    /// The address of the version's content.
    pub content: Option<String>,
}

#[derive(Deserialize)]
struct History {
    versions: Vec<Version>,
}

/// The address of `bytes`: `sha256:` and the digest in lowercase hex.
pub fn address(bytes: &[u8]) -> String {
    let mut address = String::from("sha256:");
    for byte in Sha256::digest(bytes) {
        // Writing to a String does not fail.
        let _ = write!(address, "{byte:02x}");
    }
    address
}

/// The token a session's requests carry.
pub enum Token<'a> {
    /// This one, on every request.
    Given(String),
    /// The one `tokens` holds for `of` when each request is sent, so that what outlasts a token,
    /// such as a slow landing, goes on with the one fetched after it.
    Latest {
        /// The tokens, replaced while the sessions last.
        tokens: &'a RwLock<Vec<String>>,
        /// Which of them, round robin.
        of: usize,
    },
}

impl From<String> for Token<'_> {
    fn from(token: String) -> Self {
        Self::Given(token)
    }
}

impl Token<'_> {
    /// The token a request sent now carries; empty where there is none to hold.
    fn current(&self) -> String {
        match self {
            Self::Given(token) => token.clone(),
            Self::Latest { tokens, of } => {
                let tokens = tokens.read().unwrap_or_else(PoisonError::into_inner);
                let at = of % tokens.len().max(1);
                tokens.get(at).cloned().unwrap_or_default()
            }
        }
    }
}

/// One repository at one server.
pub struct Session<'a> {
    api: &'a Api,
    base: &'a str,
    token: Token<'a>,
    organisation: &'a str,
    repository: &'a str,
}

impl Session<'_> {
    /// The URL of `tail` below the repository's.
    pub fn repository_url(&self, tail: &str) -> String {
        format!(
            "{}/v1/orgs/{}/repos/{}/{tail}",
            self.base, self.organisation, self.repository
        )
    }

    /// A request of `method` to `url`, for a call this type has no method of its own for; it goes
    /// out through [`Session::send`].
    pub fn request(&self, method: reqwest::Method, url: &str) -> RequestBuilder {
        self.api.http.request(method, url)
    }

    /// Sends a request to the API; `None` where it got no answer.
    pub async fn send(&self, request: RequestBuilder) -> Option<Response> {
        self.api.requests.fetch_add(1, Ordering::Relaxed);
        request.bearer_auth(self.token.current()).send().await.ok()
    }

    /// Moves bytes the way `grant` says, with no token; `body` is what an upload sends.
    ///
    /// # Errors
    ///
    /// The status of the store's answer where it is not a success, and 0 where none came.
    pub async fn transfer(&self, grant: &Grant, body: Vec<u8>) -> Result<Vec<u8>, Status> {
        let put = grant.method == "PUT";
        let mut request = self.api.http.request(
            if put {
                reqwest::Method::PUT
            } else {
                reqwest::Method::GET
            },
            &grant.url,
        );
        for header in &grant.headers {
            request = request.header(&header.name, &header.value);
        }
        if put {
            request = request.body(body);
        }
        let answer = request.send().await.map_err(|_| Status::MIN)?;
        let status = answer.status().as_u16();
        if !succeeded(status) {
            return Err(status);
        }
        answer
            .bytes()
            .await
            .map(|bytes| bytes.to_vec())
            .map_err(|_| Status::MIN)
    }

    /// Stages `content` at `path` in the draft `draft`: the grant, the upload to the object store,
    /// its acceptance (ADR 0113) and the staging. Content the draft holds is not uploaded again.
    pub async fn stage(&self, draft: &str, path: &str, content: &[u8]) -> Status {
        let address = address(content);
        let upload = json!({
            "draft": draft,
            "contents": [{ "address": address, "size": content.len() }],
        });
        let request = self
            .api
            .http
            .post(self.repository_url("uploads"))
            .json(&upload);
        let Some(answer) = self.send(request).await else {
            return 0;
        };
        let status = answer.status().as_u16();
        if !succeeded(status) {
            return status;
        }
        let Ok(granted) = answer.json::<UploadGrants>().await else {
            return 0;
        };
        if let Some(granted) = granted.grants.first() {
            if let Err(status) = self.transfer(&granted.grant, content.to_vec()).await {
                return status;
            }
            let acceptance = json!({ "draft": draft, "uploads": [granted.upload] });
            let request = self
                .api
                .http
                .post(self.repository_url("uploads/accept"))
                .json(&acceptance);
            let Some(answer) = self.send(request).await else {
                return 0;
            };
            let status = answer.status().as_u16();
            if !succeeded(status) {
                return status;
            }
            match answer.json::<UploadAcceptance>().await {
                Ok(accepted) if accepted.accepted.contains(&granted.upload) => {}
                _ => return 0,
            }
        }
        let staged = json!({ "kind": "regular", "content": address });
        let request = self
            .api
            .http
            .put(self.repository_url(&format!("drafts/{draft}/files/{path}")))
            .json(&staged);
        self.send(request)
            .await
            .map_or(0, |answer| answer.status().as_u16())
    }

    /// Lands the draft `draft` with `message`.
    pub async fn land(&self, draft: &str, message: &str) -> Landing {
        let request = self
            .api
            .http
            .post(self.repository_url(&format!("drafts/{draft}/land")))
            .json(&json!({ "message": message }));
        let Some(answer) = self.send(request).await else {
            return Landing {
                status: 0,
                lost_swap: false,
                changeset: None,
            };
        };
        let status = answer.status().as_u16();
        if succeeded(status) {
            let changeset = answer
                .json::<Landed>()
                .await
                .ok()
                .map(|landed| landed.changeset);
            return Landing {
                status,
                lost_swap: false,
                changeset,
            };
        }
        let detail = if status == 409 {
            answer.json::<Problem>().await.map(|problem| problem.detail)
        } else {
            Ok(String::new())
        };
        Landing {
            status,
            lost_swap: detail.is_ok_and(|detail| is_lost_swap(&detail)),
            changeset: None,
        }
    }

    /// The bytes of the file at `path` on `main`: the lookup and the download from the object
    /// store; the status is the first one that is not a success.
    pub async fn read(&self, path: &str) -> (Status, Vec<u8>) {
        let request = self
            .api
            .http
            .get(self.repository_url(&format!("files/{path}")));
        let Some(answer) = self.send(request).await else {
            return (0, Vec::new());
        };
        let status = answer.status().as_u16();
        if !succeeded(status) {
            return (status, Vec::new());
        }
        let Ok(file) = answer.json::<File>().await else {
            return (0, Vec::new());
        };
        match self.transfer(&file.download, Vec::new()).await {
            Ok(bytes) => (status, bytes),
            Err(status) => (status, Vec::new()),
        }
    }

    /// The history of the file at `path`.
    pub async fn log(&self, path: &str) -> Status {
        let request = self
            .api
            .http
            .get(self.repository_url(&format!("history/{path}")));
        self.send(request)
            .await
            .map_or(0, |answer| answer.status().as_u16())
    }

    /// The versions of the file at `path`, newest first, with the status that ended the request.
    pub async fn versions(&self, path: &str) -> (Status, Vec<Version>) {
        let request = self
            .api
            .http
            .get(self.repository_url(&format!("history/{path}")));
        let Some(answer) = self.send(request).await else {
            return (0, Vec::new());
        };
        let status = answer.status().as_u16();
        if !succeeded(status) {
            return (status, Vec::new());
        }
        match answer.json::<History>().await {
            Ok(history) => (status, history.versions),
            Err(_) => (0, Vec::new()),
        }
    }

    /// The id of the principal the session's token identifies, as `GET /v1/principal` answers it;
    /// `None` where it got no such answer.
    pub async fn principal_id(&self) -> Option<String> {
        let request = self.api.http.get(format!("{}/v1/principal", self.base));
        let answer = self.send(request).await?;
        if !succeeded(answer.status().as_u16()) {
            return None;
        }
        let body: serde_json::Value = answer.json().await.ok()?;
        body.get("id")?.as_str().map(str::to_owned)
    }

    /// Sends `body` as the JSON of a request of `method` to `url` below the API root, for the
    /// administration a scenario sets up with; the answer is `None` where it got none.
    pub async fn administer(
        &self,
        method: reqwest::Method,
        url: &str,
        body: &serde_json::Value,
    ) -> Status {
        let request = self
            .api
            .http
            .request(method, format!("{}/v1/{url}", self.base))
            .json(body);
        self.send(request)
            .await
            .map_or(0, |answer| answer.status().as_u16())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_request_to_a_server_that_never_answers_ends_at_its_bound() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let _held = tokio::spawn(async move {
            let connection = listener.accept().await;
            tokio::time::sleep(Duration::from_secs(30)).await;
            drop(connection);
        });
        let failure = bounded(Duration::from_millis(200))
            .get(format!("http://{address}/"))
            .send()
            .await
            .unwrap_err();
        assert!(failure.is_timeout());
    }

    #[tokio::test]
    async fn each_request_of_a_session_carries_the_token_held_when_it_is_sent() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().fallback(|headers: axum::http::HeaderMap| async move {
            headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned()
        });
        tokio::spawn(async move { axum::serve(listener, app).await });
        let tokens = RwLock::new(vec!["first".to_owned()]);
        let api = Api::new();
        let session = api.session(
            &base,
            Token::Latest {
                tokens: &tokens,
                of: 1,
            },
            "o",
            "r",
        );
        let sent = async || {
            let answer = session.send(session.request(reqwest::Method::GET, &base));
            answer.await.unwrap().text().await.unwrap()
        };
        assert_eq!(sent().await, "Bearer first");
        *tokens.write().unwrap() = vec!["second".to_owned()];
        assert_eq!(sent().await, "Bearer second");
    }

    #[test]
    fn addresses_bytes_by_their_sha256_in_lowercase_hex() {
        assert_eq!(
            address(b"abc"),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn tells_a_lost_swap_from_a_conflict_by_the_detail() {
        assert!(is_lost_swap("main moved while landing; land again"));
        assert!(is_lost_swap("main moved; try again"));
        assert!(!is_lost_swap(
            "the draft conflicts with changes landed on main since its base"
        ));
        assert!(!is_lost_swap("the draft's base is not on main"));
    }
}
