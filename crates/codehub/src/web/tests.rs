//! The web role against an issuer, an API and an object store that stand in for the real ones,
//! each an HTTP server in this process.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aws_lc_rs::encoding::AsDer as _;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Form, Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use jsonwebtoken::{EncodingKey, Header};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::issuer::{IssuerClient, Registration};
use super::routes::{Clock, Refreshes, Web, router};
use super::session::{Sealer, Sessions};

const ORIGIN: &str = "https://codehub.test";
const CLIENT: &str = "codehub-web";
const AUDIENCE: &str = "codehub";

/// Locks `mutex`, which no test thread poisons.
fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap()
}

/// The stand-in issuer: it signs with one P-256 key, takes each code and refresh token once, and
/// records what it is asked.
struct Issuer {
    url: Mutex<String>,
    key: EncodingKey,
    jwk: Value,
    /// The `aud` of the access tokens it issues.
    access_audience: Mutex<Value>,
    /// The `nonce` of the ID tokens it issues, none for the one the code was asked with.
    nonce_override: Mutex<Option<String>>,
    /// Each code's PKCE challenge and nonce.
    codes: Mutex<HashMap<String, (String, String)>>,
    refresh_tokens: Mutex<HashSet<String>>,
    revoked: Mutex<Vec<String>>,
    /// Whether a code's tokens carry a refresh token.
    gives_refresh: Mutex<bool>,
    token_calls: AtomicUsize,
    refresh_calls: AtomicUsize,
    /// How long it takes to answer a refresh.
    refresh_delay: Mutex<Duration>,
    /// The status it refuses the client with, by `invalid_client`, none where it takes it.
    refuses_client: Mutex<Option<StatusCode>>,
    minted: AtomicUsize,
    /// Every token and code it gave out.
    secrets: Mutex<Vec<String>>,
    /// The form of each request to its token and revocation endpoints, in order.
    forms: Mutex<Vec<HashMap<String, String>>>,
}

impl Issuer {
    fn new() -> Arc<Self> {
        let pkcs8 = aws_lc_rs::signature::EcdsaKeyPair::generate_pkcs8(
            &aws_lc_rs::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &aws_lc_rs::rand::SystemRandom::new(),
        )
        .unwrap();
        let key = EncodingKey::from_ec_der(pkcs8.as_ref());
        let mut jwk = serde_json::to_value(
            jsonwebtoken::jwk::Jwk::from_encoding_key(&key, jsonwebtoken::Algorithm::ES256)
                .unwrap(),
        )
        .unwrap();
        jwk["kid"] = json!("k1");
        Arc::new(Self {
            url: Mutex::new(String::new()),
            key,
            jwk,
            access_audience: Mutex::new(json!(AUDIENCE)),
            nonce_override: Mutex::new(None),
            codes: Mutex::default(),
            refresh_tokens: Mutex::default(),
            revoked: Mutex::default(),
            gives_refresh: Mutex::new(true),
            token_calls: AtomicUsize::new(0),
            refresh_calls: AtomicUsize::new(0),
            refresh_delay: Mutex::new(Duration::ZERO),
            refuses_client: Mutex::new(None),
            minted: AtomicUsize::new(0),
            secrets: Mutex::default(),
            forms: Mutex::default(),
        })
    }

    fn url(&self) -> String {
        locked(&self.url).clone()
    }

    fn sign(&self, claims: &Value) -> String {
        let mut header = Header::new(jsonwebtoken::Algorithm::ES256);
        header.kid = Some("k1".to_owned());
        let token = jsonwebtoken::encode(&header, claims, &self.key).unwrap();
        locked(&self.secrets).push(token.clone());
        token
    }

    fn fresh(&self, prefix: &str) -> String {
        let value = format!("{prefix}-{}", self.minted.fetch_add(1, Ordering::SeqCst));
        locked(&self.secrets).push(value.clone());
        value
    }

    /// A code for a sign-in that asked with `challenge` and `nonce`, as the issuer gives one once
    /// the person has approved.
    fn approve(&self, challenge: &str, nonce: &str) -> String {
        let code = self.fresh("code");
        locked(&self.codes).insert(code.clone(), (challenge.to_owned(), nonce.to_owned()));
        code
    }

    fn tokens(&self, nonce: Option<&str>, refresh: bool) -> Value {
        let now = crate::unix_now();
        let access = self.sign(&json!({
            "iss": self.url(), "sub": "person-1", "aud": locked(&self.access_audience).clone(),
            "exp": now + 300, "iat": now,
        }));
        let mut tokens =
            json!({ "access_token": access, "token_type": "Bearer", "expires_in": 300 });
        if refresh {
            let refresh_token = self.fresh("refresh");
            locked(&self.refresh_tokens).insert(refresh_token.clone());
            tokens["refresh_token"] = json!(refresh_token);
        }
        if let Some(nonce) = nonce {
            let nonce = locked(&self.nonce_override)
                .clone()
                .unwrap_or(nonce.to_owned());
            tokens["id_token"] = json!(self.sign(&json!({
                "iss": self.url(), "sub": "person-1", "aud": CLIENT, "exp": now + 300,
                "iat": now, "nonce": nonce, "name": "Ada Lovelace",
            })));
        }
        tokens
    }
}

async fn discovery(State(issuer): State<Arc<Issuer>>) -> Response {
    let url = issuer.url();
    axum::Json(json!({
        "issuer": url,
        "authorization_endpoint": format!("{url}/authorize"),
        "token_endpoint": format!("{url}/token"),
        "jwks_uri": format!("{url}/jwks"),
        "revocation_endpoint": format!("{url}/revoke"),
    }))
    .into_response()
}

async fn jwks(State(issuer): State<Arc<Issuer>>) -> Response {
    axum::Json(json!({ "keys": [issuer.jwk.clone()] })).into_response()
}

fn invalid_grant() -> Response {
    (
        StatusCode::BAD_REQUEST,
        axum::Json(json!({ "error": "invalid_grant" })),
    )
        .into_response()
}

async fn token(
    State(issuer): State<Arc<Issuer>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    issuer.token_calls.fetch_add(1, Ordering::SeqCst);
    locked(&issuer.forms).push(form.clone());
    if let Some(status) = *locked(&issuer.refuses_client) {
        return (status, axum::Json(json!({ "error": "invalid_client" }))).into_response();
    }
    if form.get("client_id").map(String::as_str) != Some(CLIENT) {
        return invalid_grant();
    }
    match form.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            let Some((challenge, nonce)) = form
                .get("code")
                .and_then(|code| locked(&issuer.codes).remove(code))
            else {
                return invalid_grant();
            };
            let verifier = form.get("code_verifier").cloned().unwrap_or_default();
            if URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != challenge {
                return invalid_grant();
            }
            let refresh = *locked(&issuer.gives_refresh);
            axum::Json(issuer.tokens(Some(&nonce), refresh)).into_response()
        }
        Some("refresh_token") => {
            issuer.refresh_calls.fetch_add(1, Ordering::SeqCst);
            let delay = *locked(&issuer.refresh_delay);
            tokio::time::sleep(delay).await;
            let taken = form
                .get("refresh_token")
                .is_some_and(|token| locked(&issuer.refresh_tokens).remove(token));
            if !taken {
                return invalid_grant();
            }
            axum::Json(issuer.tokens(None, true)).into_response()
        }
        _ => invalid_grant(),
    }
}

async fn revoke(
    State(issuer): State<Arc<Issuer>>,
    Form(form): Form<HashMap<String, String>>,
) -> StatusCode {
    locked(&issuer.forms).push(form.clone());
    if let Some(token) = form.get("token") {
        locked(&issuer.refresh_tokens).remove(token);
        locked(&issuer.revoked).push(token.clone());
    }
    StatusCode::OK
}

/// A request the stand-in API received.
struct Received {
    method: Method,
    uri: String,
    headers: HeaderMap,
    body: Bytes,
}

/// The stand-in API and object store, which records what it receives.
#[derive(Default)]
struct Api {
    url: Mutex<String>,
    received: Mutex<Vec<Received>>,
    store_reads: AtomicUsize,
}

impl Api {
    fn received(&self) -> usize {
        locked(&self.received).len()
    }
}

/// The large file's length: one byte over the limit.
const LARGE: usize = 2 * 1024 * 1024 + 1;

async fn api(
    State(api): State<Arc<Api>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().to_owned();
    locked(&api.received).push(Received {
        method,
        uri: uri.to_string(),
        headers: headers.clone(),
        body,
    });
    let bearer = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("Bearer ey"));
    if !bearer {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let download = |name: &str| {
        json!({
            "kind": "regular", "chunked": false, "chunks": [],
            "download": {
                "url": format!("{}/store/{name}", locked(&api.url)), "method": "GET",
                "headers": [{ "name": "x-grant", "value": "signed" }], "expires_at": 0,
            },
        })
    };
    match path.as_str() {
        "/v1/principal" => axum::Json(json!({ "id": "p" })).into_response(),
        "/v1/orgs/o/repos/r/files/small.txt" => axum::Json(download("small")).into_response(),
        "/v1/orgs/o/repos/r/files/large.txt" => axum::Json(download("large")).into_response(),
        "/v1/orgs/o/repos/r/files/chunked.bin" => {
            let mut file = download("chunked");
            file["chunked"] = json!(true);
            axum::Json(file).into_response()
        }
        "/v1/orgs/o/repos/r/cached" => ([("cache-control", "max-age=60")], "{}").into_response(),
        _ => (
            StatusCode::OK,
            [
                ("content-type", "application/json"),
                ("etag", "\"e1\""),
                ("set-cookie", "api=1"),
                ("www-authenticate", "Bearer"),
                ("x-other", "1"),
            ],
            "{\"ok\":true}",
        )
            .into_response(),
    }
}

async fn store(
    State(api): State<Arc<Api>>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    api.store_reads.fetch_add(1, Ordering::SeqCst);
    if headers.get("x-grant").is_none() {
        return StatusCode::FORBIDDEN.into_response();
    }
    match name.as_str() {
        "small" => "<b>hello</b>\n".into_response(),
        "large" => vec![b'a'; LARGE].into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    url
}

/// A directory of a built app, removed when dropped.
struct BuiltApp(PathBuf);

impl BuiltApp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "codehub-web-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::write(
            root.join("index.html"),
            "<!doctype html><title>codehub</title>",
        )
        .unwrap();
        std::fs::write(root.join("assets/app-1a2b.js"), "console.log(1)").unwrap();
        std::fs::write(
            root.parent().unwrap().join("codehub-web-outside.txt"),
            "outside",
        )
        .unwrap();
        Self(root)
    }
}

impl Drop for BuiltApp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A random key file's content.
fn key_text() -> String {
    let mut key = [0_u8; 32];
    aws_lc_rs::rand::fill(&mut key).unwrap();
    STANDARD.encode(key)
}

/// The web role over the stand-ins, served on a local address, with a clock the test moves.
struct Harness {
    url: String,
    issuer: Arc<Issuer>,
    api: Arc<Api>,
    ahead: Arc<AtomicI64>,
    http: reqwest::Client,
    _app: BuiltApp,
}

/// A sign-in started: its cookie and what it sent the issuer.
struct Started {
    cookie: String,
    state: String,
    nonce: String,
    challenge: String,
    location: String,
}

impl Harness {
    /// The status the role answers `GET path`, sent as written: an HTTP client would resolve its
    /// dot segments first.
    async fn raw_status(&self, path: &str, cookie: &str) -> u16 {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let address = self.url.trim_start_matches("http://");
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {address}\r\nCookie: __Host-codehub={cookie}\r\n\
             Connection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).await.unwrap();
        let answer = String::from_utf8_lossy(&answer);
        answer.split(' ').nth(1).unwrap().parse().unwrap()
    }

    async fn start() -> Self {
        Self::with_key(&key_text()).await
    }

    async fn with_key(key: &str) -> Self {
        Self::build(Sealer::from_key_text(key).unwrap(), None).await
    }

    async fn sealing(sealer: Sealer) -> Self {
        Self::build(sealer, None).await
    }

    /// The role authenticating to the issuer by assertions `signer` signs.
    async fn signing(signer: Arc<dyn jwt_signer::Signer>) -> Self {
        Self::build(Sealer::from_key_text(&key_text()).unwrap(), Some(signer)).await
    }

    async fn build(sealer: Sealer, signer: Option<Arc<dyn jwt_signer::Signer>>) -> Self {
        let issuer = Issuer::new();
        let issuer_url = serve(
            Router::new()
                .route("/.well-known/openid-configuration", get(discovery))
                .route("/jwks", get(jwks))
                .route("/token", post(token))
                .route("/revoke", post(revoke))
                .with_state(Arc::clone(&issuer)),
        )
        .await;
        *locked(&issuer.url) = issuer_url.clone();
        let api_state = Arc::new(Api::default());
        let api_url = serve(
            Router::new()
                .route("/store/{name}", get(store))
                .fallback(any(api))
                .with_state(Arc::clone(&api_state)),
        )
        .await;
        *locked(&api_state.url) = api_url.clone();
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let client = Arc::new(IssuerClient::new(
            http.clone(),
            Registration {
                issuer: issuer_url,
                client_id: CLIENT.to_owned(),
                redirect_uri: format!("{ORIGIN}/auth/callback"),
                scope: "openid offline_access".to_owned(),
                resource: Some("https://codehub.test/v1".to_owned()),
                audience: AUDIENCE.to_owned(),
                signer,
            },
        ));
        client.read().await.unwrap();
        let ahead = Arc::new(AtomicI64::new(0));
        let clock = {
            let ahead = Arc::clone(&ahead);
            Clock(Arc::new(move || {
                crate::unix_now() + ahead.load(Ordering::SeqCst)
            }))
        };
        let app = BuiltApp::new();
        let web = Arc::new(Web {
            origin: ORIGIN.to_owned(),
            api: api_url,
            root: app.0.clone(),
            garam: Some("https://garam.test".to_owned()),
            lifetime: 43_200,
            issuer: client,
            sessions: Sessions::new(sealer),
            http: http.clone(),
            clock,
            refreshes: Refreshes::default(),
        });
        Self {
            url: serve(router(web)).await,
            issuer,
            api: api_state,
            ahead,
            http,
            _app: app,
        }
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        headers: &[(&str, &str)],
    ) -> reqwest::Response {
        let mut request = self.http.request(method, format!("{}{path}", self.url));
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.send().await.unwrap()
    }

    async fn get(&self, path: &str, cookie: Option<&str>) -> reqwest::Response {
        let cookie = cookie.map(|cookie| format!("__Host-codehub={cookie}"));
        let headers: Vec<(&str, &str)> = cookie
            .iter()
            .map(|cookie| ("cookie", cookie.as_str()))
            .collect();
        self.send(Method::GET, path, &headers).await
    }

    /// `POST path` with the session `cookie` and `origin`.
    async fn post(&self, path: &str, cookie: &str, origin: &str) -> reqwest::Response {
        let cookie = format!("__Host-codehub={cookie}");
        self.send(
            Method::POST,
            path,
            &[("cookie", &cookie), ("origin", origin)],
        )
        .await
    }

    async fn begin(&self, return_to: &str) -> Started {
        let answer = self
            .get(
                &format!("/auth/login?return_to={}", urlencode(return_to)),
                None,
            )
            .await;
        assert_eq!(answer.status(), StatusCode::SEE_OTHER);
        let cookie = set_cookie(&answer, "__Host-codehub-login").unwrap();
        let location = header(&answer, "location");
        let query: HashMap<String, String> = reqwest::Url::parse(&location)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        Started {
            cookie,
            state: query["state"].clone(),
            nonce: query["nonce"].clone(),
            challenge: query["code_challenge"].clone(),
            location,
        }
    }

    async fn callback(&self, login_cookie: &str, query: &str) -> reqwest::Response {
        let cookie = format!("__Host-codehub-login={login_cookie}");
        self.send(
            Method::GET,
            &format!("/auth/callback?{query}"),
            &[("cookie", &cookie)],
        )
        .await
    }

    /// Signs in to the end and answers the session cookie.
    async fn sign_in(&self) -> String {
        let started = self.begin("/").await;
        let code = self.issuer.approve(&started.challenge, &started.nonce);
        let answer = self
            .callback(
                &started.cookie,
                &format!("code={code}&state={}", started.state),
            )
            .await;
        assert_eq!(
            answer.status(),
            StatusCode::SEE_OTHER,
            "{}",
            answer.text().await.unwrap()
        );
        set_cookie(&answer, "__Host-codehub").unwrap()
    }
}

/// `text` percent-encoded for a query, `/` kept.
fn urlencode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

fn header(answer: &reqwest::Response, name: &str) -> String {
    answer
        .headers()
        .get(name)
        .map(|value| value.to_str().unwrap().to_owned())
        .unwrap_or_default()
}

/// The value the answer's `Set-Cookie` gives the cookie `name`, none where it sets none or clears
/// it.
fn set_cookie(answer: &reqwest::Response, name: &str) -> Option<String> {
    answer
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| {
            let (pair, attributes) = value.split_once(';')?;
            let (key, value) = pair.split_once('=')?;
            (key == name && !attributes.contains("Max-Age=0")).then(|| value.to_owned())
        })
}

/// Whether the answer clears the cookie `name`.
fn clears(answer: &reqwest::Response, name: &str) -> bool {
    answer
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| value.starts_with(&format!("{name}=;")) && value.contains("Max-Age=0"))
}

#[tokio::test]
async fn signs_in_and_out_and_sends_the_issuer_the_code_flow_with_pkce() {
    let harness = Harness::start().await;
    let before = crate::unix_now();
    let started = harness.begin("/orgs/o/repos/r").await;
    let request = reqwest::Url::parse(&started.location).unwrap();
    assert_eq!(request.path(), "/authorize");
    let query: HashMap<String, String> = request.query_pairs().into_owned().collect();
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["client_id"], CLIENT);
    assert_eq!(query["redirect_uri"], format!("{ORIGIN}/auth/callback"));
    assert_eq!(query["code_challenge_method"], "S256");
    assert_eq!(query["resource"], "https://codehub.test/v1");
    assert_eq!(query["scope"], "openid offline_access");
    assert!(started.state.len() >= 43 && started.nonce.len() >= 43);

    let code = harness.issuer.approve(&started.challenge, &started.nonce);
    let answer = harness
        .callback(
            &started.cookie,
            &format!("code={code}&state={}", started.state),
        )
        .await;
    assert_eq!(answer.status(), StatusCode::SEE_OTHER);
    assert_eq!(header(&answer, "location"), "/orgs/o/repos/r");
    assert!(clears(&answer, "__Host-codehub-login"));
    let set = header(&answer, "set-cookie");
    let session_cookie = answer
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|value| value.to_str().unwrap())
        .find(|value| value.starts_with("__Host-codehub="))
        .unwrap()
        .to_owned();
    for attribute in ["Path=/", "HttpOnly", "Secure", "SameSite=Lax"] {
        assert!(session_cookie.contains(attribute), "{session_cookie} {set}");
    }
    let cookie = set_cookie(&answer, "__Host-codehub").unwrap();

    let session = harness.get("/auth/session", Some(&cookie)).await;
    assert_eq!(session.status(), StatusCode::OK);
    let session: Value = session.json().await.unwrap();
    assert_eq!(session["name"], "Ada Lovelace");
    assert_eq!(session["garam_url"], "https://garam.test");
    // The access token's expiry, which the fake issuer sets 300 seconds after it signs.
    let expires_at = session["expires_at"].as_i64().unwrap();
    assert!((before + 300..=crate::unix_now() + 300).contains(&expires_at));

    let out = harness.post("/auth/logout", &cookie, ORIGIN).await;
    assert_eq!(out.status(), StatusCode::NO_CONTENT);
    assert!(clears(&out, "__Host-codehub"));
    assert_eq!(locked(&harness.issuer.revoked).len(), 1);
}

#[tokio::test]
async fn refuses_an_access_token_whose_audience_is_not_codehubs_alone() {
    let harness = Harness::start().await;
    // The control: codehub's audience alone, as a string and as a one-element array.
    for audience in [json!(AUDIENCE), json!([AUDIENCE])] {
        *locked(&harness.issuer.access_audience) = audience;
        harness.sign_in().await;
    }
    for audience in [json!("garam"), json!([AUDIENCE, "garam"]), json!([])] {
        *locked(&harness.issuer.access_audience) = audience.clone();
        let started = harness.begin("/").await;
        let code = harness.issuer.approve(&started.challenge, &started.nonce);
        let answer = harness
            .callback(
                &started.cookie,
                &format!("code={code}&state={}", started.state),
            )
            .await;
        assert_eq!(answer.status(), StatusCode::BAD_REQUEST, "{audience}");
        assert_eq!(set_cookie(&answer, "__Host-codehub"), None, "{audience}");
        assert!(answer.text().await.unwrap().contains("audience"));
    }
}

#[tokio::test]
async fn refuses_a_callback_whose_state_or_nonce_differs() {
    let harness = Harness::start().await;
    let started = harness.begin("/").await;
    let code = harness.issuer.approve(&started.challenge, &started.nonce);
    let answer = harness
        .callback(&started.cookie, &format!("code={code}&state=another"))
        .await;
    assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
    assert!(clears(&answer, "__Host-codehub-login"));
    assert!(answer.text().await.unwrap().contains("state"));
    // The state is checked before the issuer is asked.
    assert_eq!(harness.issuer.token_calls.load(Ordering::SeqCst), 0);

    *locked(&harness.issuer.nonce_override) = Some("another".to_owned());
    let started = harness.begin("/").await;
    let code = harness.issuer.approve(&started.challenge, &started.nonce);
    let answer = harness
        .callback(
            &started.cookie,
            &format!("code={code}&state={}", started.state),
        )
        .await;
    assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
    assert!(answer.text().await.unwrap().contains("ID token"));

    // The control: the same sign-in with the nonce it was asked with ends in a session.
    *locked(&harness.issuer.nonce_override) = None;
    harness.sign_in().await;
}

#[tokio::test]
async fn refuses_a_code_used_twice_and_a_callback_without_its_cookie() {
    let harness = Harness::start().await;
    let started = harness.begin("/").await;
    let code = harness.issuer.approve(&started.challenge, &started.nonce);
    let query = format!("code={code}&state={}", started.state);
    // The control: the code's first use signs in.
    assert_eq!(
        harness.callback(&started.cookie, &query).await.status(),
        StatusCode::SEE_OTHER
    );
    let calls = harness.issuer.token_calls.load(Ordering::SeqCst);

    // The browser holds no sign-in cookie after the first callback, so the second is refused
    // before the issuer is asked.
    let again = harness
        .send(Method::GET, &format!("/auth/callback?{query}"), &[])
        .await;
    assert_eq!(again.status(), StatusCode::BAD_REQUEST);
    assert_eq!(harness.issuer.token_calls.load(Ordering::SeqCst), calls);

    // A copy of the sign-in cookie replayed with the code is refused by the issuer.
    let replayed = harness.callback(&started.cookie, &query).await;
    assert_eq!(replayed.status(), StatusCode::BAD_REQUEST);
    assert_eq!(set_cookie(&replayed, "__Host-codehub"), None);
    assert!(replayed.text().await.unwrap().contains("refused the code"));
}

#[tokio::test]
async fn refuses_a_changed_cookie_and_one_sealed_under_another_key() {
    let harness = Harness::start().await;
    let cookie = harness.sign_in().await;
    // The control: the cookie as sealed opens.
    assert_eq!(
        harness.get("/auth/session", Some(&cookie)).await.status(),
        StatusCode::OK
    );
    let mut sealed = URL_SAFE_NO_PAD.decode(&cookie).unwrap();
    let last = sealed.len() - 1;
    sealed[last] ^= 1;
    let changed = URL_SAFE_NO_PAD.encode(&sealed);
    let answer = harness.get("/auth/session", Some(&changed)).await;
    assert_eq!(answer.status(), StatusCode::UNAUTHORIZED);
    assert!(clears(&answer, "__Host-codehub"));
    let forwarded = harness.get("/web/api/orgs", Some(&changed)).await;
    assert_eq!(forwarded.status(), StatusCode::UNAUTHORIZED);

    let other = Harness::start().await;
    let elsewhere = other.sign_in().await;
    assert_eq!(
        harness
            .get("/auth/session", Some(&elsewhere))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        harness
            .get("/auth/session", Some("not-sealed"))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn refuses_a_write_from_another_origin_before_opening_the_cookie() {
    let harness = Harness::start().await;
    let cookie = harness.sign_in().await;
    let received = harness.api.received();
    for path in ["/web/api/orgs/o/repos", "/auth/refresh", "/auth/logout"] {
        for origin in [
            "https://evil.test",
            "https://codehub.test.evil.test",
            "null",
        ] {
            let answer = harness.post(path, &cookie, origin).await;
            assert_eq!(answer.status(), StatusCode::FORBIDDEN, "{path} {origin}");
        }
        let answer = harness
            .send(
                Method::POST,
                path,
                &[("cookie", &format!("__Host-codehub={cookie}"))],
            )
            .await;
        assert_eq!(
            answer.status(),
            StatusCode::FORBIDDEN,
            "{path} without an origin"
        );
    }
    assert_eq!(harness.api.received(), received);
    assert!(locked(&harness.issuer.revoked).is_empty());
    // The control: the role's own origin is forwarded, and a read needs none.
    let answer = harness.post("/web/api/orgs/o/repos", &cookie, ORIGIN).await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(
        harness.get("/web/api/orgs", Some(&cookie)).await.status(),
        StatusCode::OK
    );
    assert_eq!(harness.api.received(), received + 2);
}

#[tokio::test]
async fn sends_the_browser_back_only_to_a_path_of_its_own_origin() {
    let harness = Harness::start().await;
    for (asked, kept) in [
        ("/orgs/o?tab=files", "/orgs/o?tab=files"),
        ("//evil.test/x", "/"),
        ("/\\evil.test", "/"),
        ("https://evil.test/", "/"),
        ("evil", "/"),
        ("/a\r\nLocation: https://evil.test", "/"),
    ] {
        let started = harness.begin(asked).await;
        let code = harness.issuer.approve(&started.challenge, &started.nonce);
        let answer = harness
            .callback(
                &started.cookie,
                &format!("code={code}&state={}", started.state),
            )
            .await;
        assert_eq!(answer.status(), StatusCode::SEE_OTHER, "{asked}");
        assert_eq!(header(&answer, "location"), kept, "{asked}");
    }
}

#[tokio::test]
async fn does_not_forward_the_routes_it_keeps_back_or_a_path_not_in_normal_form() {
    let harness = Harness::start().await;
    let cookie = harness.sign_in().await;
    let received = harness.api.received();
    for path in [
        "/web/api/runner/jobs/claim",
        "/web/api/job/1",
        "/web/api/registry/token",
        "/web/api/npm/o/x",
        "/web/api/orgs/../runner/jobs",
        "/web/api/orgs/./o",
        "/web/api/orgs//o",
        "/web/api/orgs%2F..%2Frunner",
        "/web/api/orgs/o%5c..",
        "/web/api/%2e%2e/runner",
        "/web/api/orgs/o/",
        "/web/api/orgs\\..\\runner/jobs/held",
        "/web/api/orgs\\..\\..\\metrics",
        "/web/content/orgs/o/repos/r/files/x\\..\\..\\..\\..\\..\\..\\..\\metrics",
        "/web/api/r%75nner/x",
    ] {
        assert_eq!(harness.raw_status(path, &cookie).await, 404, "{path}");
    }
    assert_eq!(harness.api.received(), received);
    // The control: a path in normal form under another first segment reaches `/v1`.
    assert_eq!(
        harness
            .get("/web/api/orgs/o/repos?limit=5", Some(&cookie))
            .await
            .status(),
        StatusCode::OK
    );
    let forwarded = &locked(&harness.api.received)[received];
    assert_eq!(forwarded.uri, "/v1/orgs/o/repos?limit=5");
}

#[tokio::test]
async fn forwards_a_query_value_that_holds_an_encoded_slash() {
    let harness = Harness::start().await;
    let cookie = harness.sign_in().await;
    let received = harness.api.received();
    let path = "orgs/o/repos/r/proposals/plan?name=fix%2Fone";
    let answer = harness
        .get(&format!("/web/api/{path}"), Some(&cookie))
        .await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(
        locked(&harness.api.received)[received].uri,
        format!("/v1/{path}")
    );
}

#[test]
fn builds_no_api_url_that_parsing_moves_off_the_path_it_was_given() {
    let api = "http://api.test:8080/base";
    // The control: a path in normal form is the URL's path letter for letter, with its query.
    assert_eq!(
        super::routes::api_url(api, "orgs/o/repos", Some("limit=5")).map(String::from),
        Some("http://api.test:8080/base/v1/orgs/o/repos?limit=5".to_owned())
    );
    for path in ["orgs\\..\\runner/jobs", "orgs/../../metrics", "orgs/./o"] {
        assert_eq!(super::routes::api_url(api, path, None), None, "{path}");
    }
}

#[tokio::test]
async fn forwards_the_token_and_the_named_headers_and_hands_back_only_the_named_ones() {
    let harness = Harness::start().await;
    let cookie = harness.sign_in().await;
    let received = harness.api.received();
    let cookie_header = format!("__Host-codehub={cookie}; other=1");
    let answer = harness
        .http
        .patch(format!("{}/web/api/orgs/o/repos/r", harness.url))
        .header("cookie", &cookie_header)
        .header("origin", ORIGIN)
        .header("content-type", "application/json")
        .header("if-match", "\"e0\"")
        .header("x-forwarded-for", "10.0.0.1")
        .header("authorization", "Bearer chosen-by-the-browser")
        .body("{\"name\":\"r\"}")
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(header(&answer, "etag"), "\"e1\"");
    assert_eq!(header(&answer, "content-type"), "application/json");
    for absent in ["set-cookie", "www-authenticate", "x-other"] {
        assert!(answer.headers().get(absent).is_none(), "{absent}");
    }
    assert_eq!(header(&answer, "cache-control"), "no-store");
    let cached = harness
        .get("/web/api/orgs/o/repos/r/cached", Some(&cookie))
        .await;
    assert_eq!(header(&cached, "cache-control"), "max-age=60");
    let forwarded = &locked(&harness.api.received)[received];
    assert_eq!(forwarded.method, Method::PATCH);
    assert_eq!(forwarded.body.as_ref(), b"{\"name\":\"r\"}");
    assert_eq!(forwarded.headers["if-match"], "\"e0\"");
    assert_eq!(forwarded.headers["content-type"], "application/json");
    let authorisation = forwarded
        .headers
        .get_all("authorization")
        .iter()
        .collect::<Vec<_>>();
    assert_eq!(authorisation.len(), 1);
    assert!(authorisation[0].to_str().unwrap().starts_with("Bearer ey"));
    for absent in ["cookie", "origin", "x-forwarded-for"] {
        assert!(forwarded.headers.get(absent).is_none(), "{absent}");
    }
}

#[tokio::test]
async fn refreshes_only_near_expiry_and_makes_two_tabs_refreshing_at_once_one_refresh() {
    let harness = Harness::start().await;
    let cookie = harness.sign_in().await;
    // The control: with more than a minute left, a refresh asks the issuer nothing.
    let early = harness.post("/auth/refresh", &cookie, ORIGIN).await;
    assert_eq!(early.status(), StatusCode::NO_CONTENT);
    assert_eq!(set_cookie(&early, "__Host-codehub"), None);
    assert_eq!(harness.issuer.refresh_calls.load(Ordering::SeqCst), 0);

    harness.ahead.store(250, Ordering::SeqCst);
    *locked(&harness.issuer.refresh_delay) = Duration::from_millis(200);
    let (first, second) = tokio::join!(
        harness.post("/auth/refresh", &cookie, ORIGIN),
        harness.post("/auth/refresh", &cookie, ORIGIN),
    );
    assert_eq!(first.status(), StatusCode::NO_CONTENT);
    assert_eq!(second.status(), StatusCode::NO_CONTENT);
    assert_eq!(harness.issuer.refresh_calls.load(Ordering::SeqCst), 1);
    let (first, second) = (
        set_cookie(&first, "__Host-codehub").unwrap(),
        set_cookie(&second, "__Host-codehub").unwrap(),
    );
    assert_eq!(first, second);
    assert_ne!(first, cookie);
    // A third tab that sends the replaced cookie within the minute gets the same session.
    let late = harness.post("/auth/refresh", &cookie, ORIGIN).await;
    assert_eq!(set_cookie(&late, "__Host-codehub").unwrap(), first);
    assert_eq!(harness.issuer.refresh_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        harness.get("/web/api/orgs", Some(&first)).await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_refresh_the_issuer_refuses_the_client_of_keeps_the_cookie_and_warns() {
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_writer({
            let captured = captured.clone();
            move || captured.clone()
        })
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let harness = Harness::start().await;
    let cookie = harness.sign_in().await;
    harness.ahead.store(250, Ordering::SeqCst);
    for status in [StatusCode::BAD_REQUEST, StatusCode::UNAUTHORIZED] {
        *locked(&harness.issuer.refuses_client) = Some(status);
        let answer = harness.post("/auth/refresh", &cookie, ORIGIN).await;
        assert_eq!(answer.status(), StatusCode::BAD_GATEWAY, "{status}");
        assert_eq!(set_cookie(&answer, "__Host-codehub"), None, "{status}");
    }
    let logs = String::from_utf8(locked(&captured.0).clone()).unwrap();
    assert!(logs.contains("WARN"), "{logs}");
    assert!(logs.contains("invalid_client"), "{logs}");
    // Once the issuer takes the client again, the same cookie refreshes.
    *locked(&harness.issuer.refuses_client) = None;
    let answer = harness.post("/auth/refresh", &cookie, ORIGIN).await;
    assert_eq!(answer.status(), StatusCode::NO_CONTENT);
    // The control: a grant the issuer refuses signs the person out.
    let other = harness.sign_in().await;
    locked(&harness.issuer.refresh_tokens).clear();
    harness.ahead.store(500, Ordering::SeqCst);
    let refused = harness.post("/auth/refresh", &other, ORIGIN).await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    assert!(clears(&refused, "__Host-codehub"));
}

#[tokio::test]
async fn a_refresh_and_a_logout_that_overlap_leave_no_session() {
    let harness = Harness::start().await;
    let cookie = harness.sign_in().await;
    harness.ahead.store(250, Ordering::SeqCst);
    *locked(&harness.issuer.refresh_delay) = Duration::from_millis(300);
    let (refreshed, out) = tokio::join!(harness.post("/auth/refresh", &cookie, ORIGIN), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        harness.post("/auth/logout", &cookie, ORIGIN).await
    });
    assert_eq!(out.status(), StatusCode::NO_CONTENT);
    assert!(clears(&out, "__Host-codehub"));
    let renewed = set_cookie(&refreshed, "__Host-codehub").unwrap();
    // Signing out revoked the refresh token it carried and the one the refresh received.
    assert_eq!(locked(&harness.issuer.revoked).len(), 2);
    for stale in [&cookie, &renewed] {
        let answer = harness.post("/auth/refresh", stale, ORIGIN).await;
        assert_eq!(answer.status(), StatusCode::UNAUTHORIZED);
        assert!(clears(&answer, "__Host-codehub"));
    }
}

#[tokio::test]
async fn ends_a_session_without_a_refresh_token_when_its_access_token_expires() {
    let harness = Harness::start().await;
    *locked(&harness.issuer.gives_refresh) = false;
    let cookie = harness.sign_in().await;
    // The control: until then the session is one.
    assert_eq!(
        harness.get("/auth/session", Some(&cookie)).await.status(),
        StatusCode::OK
    );
    harness.ahead.store(301, Ordering::SeqCst);
    assert_eq!(
        harness.get("/auth/session", Some(&cookie)).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn hands_on_a_files_content_as_plain_text_up_to_two_mebibytes() {
    let harness = Harness::start().await;
    let cookie = harness.sign_in().await;
    let small = harness
        .get("/web/content/orgs/o/repos/r/files/small.txt", Some(&cookie))
        .await;
    assert_eq!(small.status(), StatusCode::OK);
    assert_eq!(header(&small, "content-type"), "text/plain; charset=utf-8");
    assert_eq!(header(&small, "x-content-type-options"), "nosniff");
    assert_eq!(header(&small, "cache-control"), "private, no-store");
    assert_eq!(small.text().await.unwrap(), "<b>hello</b>\n");
    let dated = harness
        .get(
            "/web/content/orgs/o/repos/r/files/small.txt?at=4b825dc6",
            Some(&cookie),
        )
        .await;
    assert_eq!(dated.status(), StatusCode::OK);
    assert_eq!(
        locked(&harness.api.received).last().unwrap().uri,
        "/v1/orgs/o/repos/r/files/small.txt?at=4b825dc6"
    );
    for path in ["large.txt", "chunked.bin"] {
        let answer = harness
            .get(
                &format!("/web/content/orgs/o/repos/r/files/{path}"),
                Some(&cookie),
            )
            .await;
        assert_eq!(answer.status(), StatusCode::PAYLOAD_TOO_LARGE, "{path}");
    }
    let reads = harness.api.store_reads.load(Ordering::SeqCst);
    let received = harness.api.received();
    for path in [
        "/web/content/orgs/o/repos/r/files/../../x",
        "/web/content/orgs/o/repos/r/branches/x",
        "/web/content/orgs/o",
    ] {
        assert_eq!(harness.raw_status(path, &cookie).await, 404, "{path}");
    }
    assert_eq!(
        harness
            .get("/web/content/orgs/o/repos/r/files/small.txt", None)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(harness.api.store_reads.load(Ordering::SeqCst), reads);
    assert_eq!(harness.api.received(), received);
}

#[tokio::test]
async fn serves_the_app_with_its_headers_and_nothing_outside_its_directory() {
    let harness = Harness::start().await;
    let asset = harness.get("/assets/app-1a2b.js", None).await;
    assert_eq!(asset.status(), StatusCode::OK);
    assert_eq!(
        header(&asset, "cache-control"),
        "public, max-age=31536000, immutable"
    );
    assert_eq!(
        header(&asset, "content-type"),
        "text/javascript; charset=utf-8"
    );
    let page = harness.get("/orgs/o/repos/r", None).await;
    assert_eq!(page.status(), StatusCode::OK);
    assert_eq!(header(&page, "cache-control"), "no-cache");
    for answer in [&asset, &page] {
        assert!(header(answer, "content-security-policy").starts_with("default-src 'self';"));
        assert_eq!(header(answer, "x-content-type-options"), "nosniff");
        assert_eq!(header(answer, "referrer-policy"), "same-origin");
    }
    for path in [
        "/assets/../../codehub-web-outside.txt",
        "/assets/%2e%2e/%2e%2e/codehub-web-outside.txt",
        "/assets/missing.js",
        "/auth/unknown",
        "/web/other",
    ] {
        assert_eq!(harness.raw_status(path, "").await, 404, "{path}");
    }
}

/// The log lines written while the test holds it.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        locked(&self.0).extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn writes_no_token_cookie_or_code_to_an_answer_a_log_or_a_url() {
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer({
            let captured = captured.clone();
            move || captured.clone()
        })
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let harness = Harness::start().await;
    let started = harness.begin("/").await;
    let code = harness.issuer.approve(&started.challenge, &started.nonce);
    let answer = harness
        .callback(
            &started.cookie,
            &format!("code={code}&state={}", started.state),
        )
        .await;
    let mut seen = vec![header(&answer, "location")];
    let cookie = set_cookie(&answer, "__Host-codehub").unwrap();
    seen.push(answer.text().await.unwrap());
    seen.push(
        harness
            .get("/auth/session", Some(&cookie))
            .await
            .text()
            .await
            .unwrap(),
    );
    harness.ahead.store(250, Ordering::SeqCst);
    let refreshed = harness.post("/auth/refresh", &cookie, ORIGIN).await;
    let renewed = set_cookie(&refreshed, "__Host-codehub").unwrap();
    seen.push(refreshed.text().await.unwrap());
    seen.push(
        harness
            .get("/web/api/orgs", Some(&renewed))
            .await
            .text()
            .await
            .unwrap(),
    );
    // A refused refresh and a replayed code each write a log line.
    let refused = harness.post("/auth/refresh", &cookie, ORIGIN).await;
    seen.push(refused.text().await.unwrap());
    let replayed = harness
        .callback(
            &started.cookie,
            &format!("code={code}&state={}", started.state),
        )
        .await;
    seen.push(replayed.text().await.unwrap());
    seen.push(
        harness
            .post("/auth/logout", &renewed, ORIGIN)
            .await
            .text()
            .await
            .unwrap(),
    );
    for forwarded in locked(&harness.api.received).iter() {
        seen.push(forwarded.uri.clone());
    }
    let logs = String::from_utf8(locked(&captured.0).clone()).unwrap();
    // The control: the log holds the lines the role wrote.
    assert!(logs.contains("a sign-in was refused"), "{logs}");
    seen.push(logs);

    let mut secrets = locked(&harness.issuer.secrets).clone();
    secrets.extend([
        cookie,
        renewed,
        started.cookie,
        started.nonce,
        started.state,
    ]);
    assert!(secrets.len() > 8);
    for secret in &secrets {
        for text in &seen {
            assert!(!text.contains(secret.as_str()), "{secret} in {text}");
        }
    }
}

#[tokio::test]
async fn authenticates_the_code_refresh_and_revocation_requests_by_a_new_assertion_each() {
    let pkcs8 = aws_lc_rs::signature::EcdsaKeyPair::generate_pkcs8(
        &aws_lc_rs::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
        &aws_lc_rs::rand::SystemRandom::new(),
    )
    .unwrap();
    let pem = format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        STANDARD.encode(pkcs8.as_ref())
    );
    let signer: Arc<dyn jwt_signer::Signer> =
        Arc::new(jwt_signer::FileSigner::new(pem.as_bytes(), None).unwrap());
    // The control: a public client sends its client id and no assertion.
    for signs in [false, true] {
        let harness = if signs {
            Harness::signing(Arc::clone(&signer)).await
        } else {
            Harness::start().await
        };
        let cookie = harness.sign_in().await;
        harness.ahead.store(250, Ordering::SeqCst);
        let refreshed = harness.post("/auth/refresh", &cookie, ORIGIN).await;
        let cookie = set_cookie(&refreshed, "__Host-codehub").unwrap();
        let out = harness.post("/auth/logout", &cookie, ORIGIN).await;
        assert_eq!(out.status(), StatusCode::NO_CONTENT);

        let forms = locked(&harness.issuer.forms).clone();
        let kinds: Vec<_> = forms
            .iter()
            .map(|form| {
                form.get("grant_type")
                    .or(form.get("token_type_hint"))
                    .unwrap()
                    .clone()
            })
            .collect();
        assert_eq!(
            kinds,
            ["authorization_code", "refresh_token", "refresh_token"]
        );
        let mut ids = HashSet::new();
        for form in &forms {
            assert_eq!(form["client_id"], CLIENT);
            if !signs {
                assert!(!form.contains_key("client_assertion"), "{form:?}");
                assert!(!form.contains_key("client_assertion_type"), "{form:?}");
                continue;
            }
            assert_eq!(
                form["client_assertion_type"],
                "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"
            );
            let assertion = &form["client_assertion"];
            let header = jsonwebtoken::decode_header(assertion).unwrap();
            assert_eq!(header.typ.as_deref(), Some("client-authentication+jwt"));
            let keys = signer.public_keys().await.unwrap();
            let jwk: jsonwebtoken::jwk::Jwk =
                serde_json::from_value(serde_json::to_value(&keys.keys[0]).unwrap()).unwrap();
            let key = jsonwebtoken::DecodingKey::from_jwk(&jwk).unwrap();
            let mut validation = jsonwebtoken::Validation::new(header.alg);
            validation.set_audience(&[harness.issuer.url()]);
            let claims: Value = jsonwebtoken::decode(assertion, &key, &validation)
                .unwrap()
                .claims;
            assert_eq!(claims["iss"], CLIENT);
            assert_eq!(claims["sub"], CLIENT);
            assert_eq!(claims["aud"], harness.issuer.url());
            assert_eq!(
                claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap(),
                30
            );
            ids.insert(claims["jti"].as_str().unwrap().to_owned());
        }
        assert_eq!(ids.len(), if signs { 3 } else { 0 });
    }
}

#[tokio::test]
async fn signing_out_forgets_what_a_refresh_gave_so_the_cookie_it_replaced_is_refused() {
    let harness = Harness::start().await;
    let first = harness.sign_in().await;
    harness.ahead.store(250, Ordering::SeqCst);
    let refreshed = harness.post("/auth/refresh", &first, ORIGIN).await;
    let second = set_cookie(&refreshed, "__Host-codehub").unwrap();
    // The control: within the minute, the replaced cookie gets the session the refresh made.
    let again = harness.post("/auth/refresh", &first, ORIGIN).await;
    assert_eq!(
        set_cookie(&again, "__Host-codehub").as_deref(),
        Some(second.as_str())
    );

    let out = harness.post("/auth/logout", &second, ORIGIN).await;
    assert_eq!(out.status(), StatusCode::NO_CONTENT);
    let after = harness.post("/auth/refresh", &first, ORIGIN).await;
    assert_eq!(after.status(), StatusCode::UNAUTHORIZED);
    assert!(clears(&after, "__Host-codehub"));
}

#[tokio::test]
async fn a_refresh_whose_browser_goes_away_still_uses_the_refresh_token_once() {
    let harness = Harness::start().await;
    let cookie = harness.sign_in().await;
    harness.ahead.store(250, Ordering::SeqCst);
    *locked(&harness.issuer.refresh_delay) = Duration::from_millis(500);
    // The browser gives up while the issuer is still answering.
    let gone = tokio::time::timeout(
        Duration::from_millis(100),
        harness.post("/auth/refresh", &cookie, ORIGIN),
    )
    .await;
    assert!(
        gone.is_err(),
        "the refresh answered before the browser went away"
    );
    tokio::time::sleep(Duration::from_millis(700)).await;

    let next = harness.post("/auth/refresh", &cookie, ORIGIN).await;
    assert_eq!(next.status(), StatusCode::NO_CONTENT);
    assert!(set_cookie(&next, "__Host-codehub").is_some());
    assert_eq!(harness.issuer.refresh_calls.load(Ordering::SeqCst), 1);
}

/// How the stand-in OpenBao answers a decryption.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Decrypting {
    Opens,
    RefusesTheCiphertext,
    Fails,
}

/// A stand-in OpenBao: a login, and Transit encryption that reverses the bytes behind a version
/// prefix and decrypts as `decrypting` says.
async fn openbao(decrypting: Arc<Mutex<Decrypting>>) -> Arc<jwt_signer::Transit> {
    async fn login() -> axum::Json<Value> {
        axum::Json(json!({ "auth": { "client_token": "t", "lease_duration": 3600 } }))
    }
    async fn encrypt(axum::Json(body): axum::Json<Value>) -> axum::Json<Value> {
        let mut bytes = STANDARD
            .decode(body["plaintext"].as_str().unwrap())
            .unwrap();
        bytes.reverse();
        let ciphertext = format!("vault:v1:{}", STANDARD.encode(bytes));
        axum::Json(json!({ "data": { "ciphertext": ciphertext } }))
    }
    async fn decrypt(
        State(decrypting): State<Arc<Mutex<Decrypting>>>,
        axum::Json(body): axum::Json<Value>,
    ) -> Response {
        match *locked(&decrypting) {
            Decrypting::RefusesTheCiphertext => {
                return (StatusCode::BAD_REQUEST, "invalid ciphertext").into_response();
            }
            Decrypting::Fails => {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            Decrypting::Opens => {}
        }
        let text = body["ciphertext"].as_str().unwrap();
        let mut bytes = STANDARD
            .decode(text.strip_prefix("vault:v1:").unwrap())
            .unwrap();
        bytes.reverse();
        axum::Json(json!({ "data": { "plaintext": STANDARD.encode(bytes) } })).into_response()
    }
    let url = serve(
        Router::new()
            .route("/v1/auth/kubernetes/login", post(login))
            .route("/v1/transit/encrypt/codehub-web", post(encrypt))
            .route("/v1/transit/decrypt/codehub-web", post(decrypt))
            .with_state(decrypting),
    )
    .await;
    transit_of(url)
}

/// The Transit client over the stand-in OpenBao at `url`.
fn transit_of(url: String) -> Arc<jwt_signer::Transit> {
    let token_file = std::env::temp_dir().join(format!(
        "codehub-web-openbao-{}-{}",
        std::process::id(),
        url.rsplit(':').next().unwrap()
    ));
    std::fs::write(&token_file, "service-account-token").unwrap();
    jwt_signer::Transit::new(
        reqwest::Client::new(),
        jwt_signer::TransitSettings {
            address: url,
            mount: "transit".to_owned(),
            auth_path: "kubernetes".to_owned(),
            role: "codehub-web".to_owned(),
            token_file,
        },
    )
}

#[tokio::test]
async fn a_cookie_transit_refuses_is_no_session_and_one_it_cannot_reach_keeps_its_cookie() {
    let decrypting = Arc::new(Mutex::new(Decrypting::Opens));
    let transit = openbao(Arc::clone(&decrypting)).await;
    let harness = Harness::sealing(Sealer::Transit {
        transit,
        key: "codehub-web".to_owned(),
    })
    .await;
    // The control: a cookie Transit opens is a session.
    let opened = harness.sign_in().await;
    assert_eq!(
        harness.get("/auth/session", Some(&opened)).await.status(),
        StatusCode::OK
    );

    let refused = harness.sign_in().await;
    *locked(&decrypting) = Decrypting::RefusesTheCiphertext;
    let answer = harness.get("/auth/session", Some(&refused)).await;
    assert_eq!(answer.status(), StatusCode::UNAUTHORIZED);
    assert!(clears(&answer, "__Host-codehub"));

    *locked(&decrypting) = Decrypting::Opens;
    let unreached = harness.sign_in().await;
    *locked(&decrypting) = Decrypting::Fails;
    let answer = harness.get("/auth/session", Some(&unreached)).await;
    assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(!clears(&answer, "__Host-codehub"));
}

/// The assertion of the sign-in verifies with the key of `document` its header names; answers
/// that `kid`.
fn verifies_the_assertion(harness: &Harness, document: &Value) -> String {
    let forms = locked(&harness.issuer.forms).clone();
    let assertion = &forms.last().unwrap()["client_assertion"];
    let header = jsonwebtoken::decode_header(assertion).unwrap();
    let kid = header.kid.unwrap();
    let jwk = document["keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|key| key["kid"] == kid.as_str())
        .unwrap_or_else(|| panic!("{document} has no key {kid}"));
    let jwk: jsonwebtoken::jwk::Jwk = serde_json::from_value(jwk.clone()).unwrap();
    let key = jsonwebtoken::DecodingKey::from_jwk(&jwk).unwrap();
    let mut validation = jsonwebtoken::Validation::new(header.alg);
    validation.set_audience(&[harness.issuer.url()]);
    jsonwebtoken::decode::<Value>(assertion, &key, &validation).unwrap();
    kid
}

/// The client's published keys, checked for their cache header and for holding nothing private.
async fn published_client_keys(harness: &Harness) -> Value {
    let answer = harness.get("/auth/jwks.json", None).await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(header(&answer, "cache-control"), "public, max-age=300");
    let document: Value = answer.json().await.unwrap();
    for key in document["keys"].as_array().unwrap() {
        for member in ["d", "p", "q", "dp", "dq", "qi", "k"] {
            assert!(key.get(member).is_none(), "{key} holds {member}");
        }
    }
    document
}

/// A stand-in OpenBao holding the client's Transit key in the versions of `pairs`, oldest first,
/// each with when it was made, and signing with the version asked for.
async fn openbao_signing(pairs: Vec<(EcdsaKeyPair, &'static str)>) -> Arc<dyn jwt_signer::Signer> {
    type Versions = Arc<Vec<(EcdsaKeyPair, &'static str)>>;
    async fn login() -> axum::Json<Value> {
        axum::Json(json!({ "auth": { "client_token": "t", "lease_duration": 3600 } }))
    }
    async fn read(State(versions): State<Versions>) -> axum::Json<Value> {
        let keys: serde_json::Map<String, Value> = versions
            .iter()
            .zip(1..)
            .map(|((pair, made), number): (_, u64)| {
                let der = pair.public_key().as_der().unwrap();
                let pem = format!(
                    "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
                    STANDARD.encode(der.as_ref())
                );
                let version = json!({ "creation_time": made, "public_key": pem });
                (number.to_string(), version)
            })
            .collect();
        axum::Json(json!({ "data": { "keys": keys } }))
    }
    async fn sign(
        State(versions): State<Versions>,
        axum::Json(body): axum::Json<Value>,
    ) -> axum::Json<Value> {
        let number = usize::try_from(body["key_version"].as_u64().unwrap()).unwrap();
        let input = STANDARD.decode(body["input"].as_str().unwrap()).unwrap();
        let signature = versions[number - 1]
            .0
            .sign(&SystemRandom::new(), &input)
            .unwrap();
        let signature = format!("vault:v{number}:{}", URL_SAFE_NO_PAD.encode(signature));
        axum::Json(json!({ "data": { "signature": signature } }))
    }
    let url = serve(
        Router::new()
            .route("/v1/auth/kubernetes/login", post(login))
            .route("/v1/transit/keys/codehub-web-client", get(read))
            .route("/v1/transit/sign/codehub-web-client", post(sign))
            .with_state(Arc::new(pairs)),
    )
    .await;
    Arc::new(jwt_signer::TransitSigner::new(
        transit_of(url),
        "codehub-web-client",
    ))
}

fn es_pair() -> EcdsaKeyPair {
    EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap()
}

#[tokio::test]
async fn publishes_the_key_that_verifies_the_clients_assertions_of_a_file_or_transit_signer() {
    let pem = format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        STANDARD.encode(es_pair().to_pkcs8v1().unwrap().as_ref())
    );
    let file: Arc<dyn jwt_signer::Signer> =
        Arc::new(jwt_signer::FileSigner::new(pem.as_bytes(), None).unwrap());
    let transit = openbao_signing(vec![(es_pair(), "2020-01-01T00:00:00Z")]).await;
    for signer in [file, transit] {
        let harness = Harness::signing(signer).await;
        harness.sign_in().await;
        let document = published_client_keys(&harness).await;
        verifies_the_assertion(&harness, &document);
    }
}

#[tokio::test]
async fn publishes_a_rotated_transit_key_before_signing_with_it() {
    // The second version is younger than any delay before a version signs.
    let signer = openbao_signing(vec![
        (es_pair(), "2020-01-01T00:00:00Z"),
        (es_pair(), "2999-01-01T00:00:00Z"),
    ])
    .await;
    let harness = Harness::signing(signer).await;
    harness.sign_in().await;
    let document = published_client_keys(&harness).await;
    let keys = document["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 2, "{document}");
    // Newest first: the assertion is signed with the older one.
    assert_eq!(
        verifies_the_assertion(&harness, &document),
        keys[1]["kid"].as_str().unwrap()
    );
}

#[tokio::test]
async fn a_public_client_publishes_no_keys() {
    let harness = Harness::start().await;
    let answer = harness.get("/auth/jwks.json", None).await;
    assert_eq!(answer.status(), StatusCode::NOT_FOUND);
}
