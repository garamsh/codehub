//! What the web role answers (ADR 0127): signing in and out, refreshing, forwarding to `/v1`,
//! file content, the app's static files, and the headers every answer carries.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Query, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware;
use axum::response::{AppendHeaders, IntoResponse, Response};
use axum::routing::{any, get, post};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::sync::OnceCell;

use super::issuer::{GrantError, IssuerClient};
use super::session::{
    LOGIN_COOKIE, LOGIN_LIFETIME, Login, MAX_COOKIE_BYTES, SESSION_COOKIE, Session, Sessions,
    Unsealed, clear_cookie, cookie, set_cookie,
};
use crate::overload::DEFAULT_BODY_SIZE;

/// Where the access token has more than this many seconds left, a refresh asks the issuer nothing.
const REFRESH_MARGIN: i64 = 60;

/// How long, in seconds, a server keeps what a refresh token gave it.
const REFRESH_MEMORY: i64 = 60;

/// The most bytes of a file's content the role hands on to view.
const CONTENT_LIMIT: usize = 2 * 1024 * 1024;

/// The first segments under `/web/api/` that are never forwarded: the runner, job, registry and
/// npm routes of `/v1`.
const UNFORWARDED: [&str; 4] = ["runner", "job", "registry", "npm"];

/// The request headers forwarded to `/v1`, beside `Authorization`.
const FORWARDED_REQUEST: [HeaderName; 4] = [
    header::ACCEPT,
    header::CONTENT_TYPE,
    header::IF_MATCH,
    header::IF_NONE_MATCH,
];

/// The answer headers handed back from `/v1`.
const FORWARDED_ANSWER: [HeaderName; 5] = [
    header::CONTENT_TYPE,
    header::ETAG,
    header::LOCATION,
    header::RETRY_AFTER,
    header::CACHE_CONTROL,
];

/// The content security policy of every answer: the role's own origin alone.
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
     img-src 'self'; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; \
     frame-ancestors 'none'; form-action 'self'";

/// Now, in seconds since the epoch; tests set it.
#[derive(Clone)]
pub(crate) struct Clock(pub(crate) Arc<dyn Fn() -> i64 + Send + Sync>);

impl Clock {
    fn now(&self) -> i64 {
        (self.0)()
    }
}

/// What every route of the role shares.
pub(crate) struct Web {
    /// The role's public origin, `scheme://host[:port]`.
    pub(crate) origin: String,
    /// The base URL under which `/v1` is served.
    pub(crate) api: String,
    /// The directory of the built app.
    pub(crate) root: PathBuf,
    /// garam's URL, which the top bar links to.
    pub(crate) garam: Option<String>,
    /// How long a session lasts after signing in, in seconds.
    pub(crate) lifetime: i64,
    pub(crate) issuer: Arc<IssuerClient>,
    pub(crate) sessions: Sessions,
    /// The client of the API and the object store, which follows no redirect.
    pub(crate) http: reqwest::Client,
    pub(crate) clock: Clock,
    pub(crate) refreshes: Refreshes,
}

/// The router of the web role over `web`.
pub(crate) fn router(web: Arc<Web>) -> Router {
    Router::new()
        .route("/auth/login", get(login))
        .route("/auth/callback", get(callback))
        .route("/auth/refresh", post(refresh))
        .route("/auth/logout", post(logout))
        .route("/auth/session", get(session))
        .route("/auth/jwks.json", get(client_keys))
        .route(
            "/web/api/{*path}",
            any(forward).layer(DefaultBodyLimit::max(DEFAULT_BODY_SIZE.get())),
        )
        .route("/web/content/{*path}", get(content))
        .route("/assets/{*path}", get(asset))
        .fallback(page)
        .layer(middleware::map_response(protected))
        .with_state(web)
}

/// The public keys of the client the role is at the issuer, for an issuer that reads them by
/// `jwks_uri`; 404 for a public client, which has none.
async fn client_keys(State(web): State<Arc<Web>>) -> Response {
    match web.issuer.signer() {
        Some(signer) => adapter_http::published_keys(signer).await,
        None => text(StatusCode::NOT_FOUND, "the client has no keys"),
    }
}

/// `response` with the headers every answer carries.
async fn protected(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    response
}

/// A plain-text answer of `status`.
fn text(status: StatusCode, body: &'static str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        body,
    )
        .into_response()
}

/// 401, clearing the session cookie.
fn signed_out() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::SET_COOKIE, clear_cookie(SESSION_COOKIE))],
        "no session",
    )
        .into_response()
}

/// Whether the request's `Origin` is the role's own.
fn same_origin(web: &Web, headers: &HeaderMap) -> bool {
    headers
        .get(header::ORIGIN)
        .is_some_and(|origin| origin.as_bytes() == web.origin.as_bytes())
}

/// Why a request has no session.
enum NoSession {
    /// It carries no cookie that opens to a session that has not ended: 401, clearing it.
    SignedOut,
    /// The sealer could not be reached: 503.
    Unavailable,
}

impl IntoResponse for NoSession {
    fn into_response(self) -> Response {
        match self {
            Self::SignedOut => signed_out(),
            Self::Unavailable => text(
                StatusCode::SERVICE_UNAVAILABLE,
                "the session cannot be opened now",
            ),
        }
    }
}

/// The session the request carries.
async fn current(web: &Web, headers: &HeaderMap) -> Result<Session, NoSession> {
    let value = cookie(headers, SESSION_COOKIE).ok_or(NoSession::SignedOut)?;
    let now = web.clock.now();
    match web.sessions.open_session(value, now).await {
        Ok(session) if session.ends_at > now => Ok(session),
        Ok(_) | Err(Unsealed::Unopened) => Err(NoSession::SignedOut),
        Err(Unsealed::Unavailable(error)) => {
            tracing::warn!(%error, "the session cookie's sealer is unavailable");
            Err(NoSession::Unavailable)
        }
    }
}

/// 32 random bytes in base64url.
fn random() -> Option<String> {
    let mut bytes = [0_u8; 32];
    aws_lc_rs::rand::fill(&mut bytes).ok()?;
    Some(URL_SAFE_NO_PAD.encode(bytes))
}

/// The PKCE `S256` challenge of `verifier` (RFC 7636).
fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// `return_to` where it is a path of this origin: one `/` followed by neither `/` nor `\`, and no
/// control character; `/` otherwise.
fn return_path(return_to: Option<&str>) -> String {
    return_to
        .filter(|path| {
            path.starts_with('/')
                && !path.starts_with("//")
                && !path.starts_with("/\\")
                && !path.chars().any(char::is_control)
        })
        .unwrap_or("/")
        .to_owned()
}

#[derive(Deserialize)]
struct LoginQuery {
    return_to: Option<String>,
}

/// Starts a sign-in: seals its `state`, `nonce` and PKCE verifier into the sign-in cookie and
/// sends the browser to the issuer.
async fn login(State(web): State<Arc<Web>>, Query(query): Query<LoginQuery>) -> Response {
    let (Some(state), Some(nonce), Some(verifier)) = (random(), random(), random()) else {
        return text(StatusCode::SERVICE_UNAVAILABLE, "no random bytes");
    };
    let Some(url) = web
        .issuer
        .authorisation_url(&state, &nonce, &challenge(&verifier))
    else {
        return text(
            StatusCode::SERVICE_UNAVAILABLE,
            "the issuer has not been read yet",
        );
    };
    let login = Login {
        state,
        nonce,
        verifier,
        return_to: return_path(query.return_to.as_deref()),
        started_at: web.clock.now(),
    };
    let sealed = match web.sessions.seal(LOGIN_COOKIE, &login).await {
        Ok(sealed) => sealed,
        Err(error) => {
            tracing::warn!(%error, "sealing the sign-in cookie failed");
            return text(
                StatusCode::SERVICE_UNAVAILABLE,
                "signing in cannot start now",
            );
        }
    };
    (
        StatusCode::SEE_OTHER,
        [
            (
                header::SET_COOKIE,
                set_cookie(LOGIN_COOKIE, &sealed, LOGIN_LIFETIME),
            ),
            (
                header::LOCATION,
                HeaderValue::from_str(&url).unwrap_or(HeaderValue::from_static("/")),
            ),
        ],
    )
        .into_response()
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// Why a sign-in did not end in a session.
enum Refused {
    /// The request or what the issuer answered is not taken: 400.
    Bad(&'static str),
    /// The issuer, the API or the sealer could not be reached: 502.
    Unavailable(&'static str),
    /// The sealed cookie would be this many bytes, more than a browser keeps: 502.
    TooLarge(usize),
}

/// Ends a sign-in: takes the issuer's code for tokens, keeps them only where they pass every
/// check, and sends the browser back where it started. The sign-in cookie is cleared in every
/// answer.
async fn callback(
    State(web): State<Arc<Web>>,
    headers: HeaderMap,
    Query(query): Query<CallbackQuery>,
) -> Response {
    let cleared = (header::SET_COOKIE, clear_cookie(LOGIN_COOKIE));
    match signed_in(&web, &headers, query).await {
        Ok((sealed, max_age, return_to)) => (
            StatusCode::SEE_OTHER,
            // Appended, since both set a cookie.
            AppendHeaders([
                cleared,
                (
                    header::SET_COOKIE,
                    set_cookie(SESSION_COOKIE, &sealed, max_age),
                ),
                (
                    header::LOCATION,
                    HeaderValue::from_str(&return_to).unwrap_or(HeaderValue::from_static("/")),
                ),
            ]),
        )
            .into_response(),
        Err(refused) => {
            let (status, reason) = match refused {
                Refused::Bad(reason) => (StatusCode::BAD_REQUEST, reason.to_owned()),
                Refused::Unavailable(reason) => (StatusCode::BAD_GATEWAY, reason.to_owned()),
                Refused::TooLarge(bytes) => (
                    StatusCode::BAD_GATEWAY,
                    format!(
                        "the session would take a cookie of {bytes} bytes, more than \
                         {MAX_COOKIE_BYTES}: the issuer's tokens are too large for this role"
                    ),
                ),
            };
            tracing::warn!(%reason, "a sign-in was refused");
            (
                status,
                [
                    cleared,
                    (
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("text/plain; charset=utf-8"),
                    ),
                ],
                format!("Signing in failed: {reason}. Nobody was signed in."),
            )
                .into_response()
        }
    }
}

/// The sealed session cookie of the sign-in `query` ends, its lifetime and the path to send the
/// browser to.
async fn signed_in(
    web: &Web,
    headers: &HeaderMap,
    query: CallbackQuery,
) -> Result<(String, i64, String), Refused> {
    let value = cookie(headers, LOGIN_COOKIE).ok_or(Refused::Bad("no sign-in is in progress"))?;
    let login = web
        .sessions
        .open_login(value)
        .await
        .map_err(|_| Refused::Bad("the sign-in cookie does not open"))?;
    let now = web.clock.now();
    if now > login.started_at.saturating_add(LOGIN_LIFETIME) {
        return Err(Refused::Bad("the sign-in took too long"));
    }
    if query.error.is_some() {
        return Err(Refused::Bad("the issuer answered an error"));
    }
    if query.state.as_deref() != Some(login.state.as_str()) {
        return Err(Refused::Bad("the state does not match"));
    }
    let code = query.code.ok_or(Refused::Bad("the issuer gave no code"))?;
    let tokens = web
        .issuer
        .redeem(&code, &login.verifier)
        .await
        .map_err(|error| match error {
            GrantError::Refused => Refused::Bad("the issuer refused the code"),
            GrantError::Unavailable(error) => {
                tracing::warn!(%error, "redeeming a code failed");
                Refused::Unavailable("the issuer could not be reached")
            }
        })?;
    let id_token = tokens
        .id_token
        .as_deref()
        .ok_or(Refused::Bad("the issuer gave no ID token"))?;
    let claims = web
        .issuer
        .verify_id_token(id_token, &login.nonce)
        .await
        .ok_or(Refused::Bad("the ID token is not taken"))?;
    let expires_at = web
        .issuer
        .verify_access_token(&tokens.access_token)
        .await
        .ok_or(Refused::Bad(
            "the access token is not a JWT whose audience is codehub's alone",
        ))?;
    accepted_by_api(web, &tokens.access_token).await?;
    let mut ends_at = now.saturating_add(web.lifetime);
    if tokens.refresh_token.is_none() {
        ends_at = ends_at.min(expires_at);
    }
    let session = Session {
        access_token: tokens.access_token,
        expires_at,
        refresh_token: tokens.refresh_token,
        name: claims.display_name(),
        ends_at,
    };
    let sealed = seal_session(web, &session).await?;
    Ok((sealed, ends_at.saturating_sub(now), login.return_to))
}

/// `session` sealed as the session cookie's value, where a browser keeps a cookie that large.
async fn seal_session(web: &Web, session: &Session) -> Result<String, Refused> {
    let sealed = web
        .sessions
        .seal(SESSION_COOKIE, session)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "sealing the session cookie failed");
            Refused::Unavailable("the session could not be sealed")
        })?;
    let bytes = SESSION_COOKIE.len() + 1 + sealed.len();
    if bytes > MAX_COOKIE_BYTES {
        return Err(Refused::TooLarge(bytes));
    }
    Ok(sealed)
}

/// Whether `/v1/principal` accepts `access_token`.
async fn accepted_by_api(web: &Web, access_token: &str) -> Result<(), Refused> {
    let answer = web
        .http
        .get(format!("{}/v1/principal", web.api))
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|error| {
            tracing::warn!(error = %error.without_url(), "asking the API who signed in failed");
            Refused::Unavailable("the API could not be reached")
        })?;
    if answer.status().is_success() {
        Ok(())
    } else {
        Err(Refused::Bad("the API does not accept the access token"))
    }
}

/// What a refresh token gave this server, kept for [`REFRESH_MEMORY`] seconds by its digest.
#[derive(Default)]
pub(crate) struct Refreshes(Mutex<HashMap<[u8; 32], Arc<Refreshing>>>);

/// One refresh token's use: whatever asks with that token while it runs waits for it.
struct Refreshing {
    started_at: i64,
    outcome: OnceCell<Renewal>,
}

/// What using a refresh token gave.
#[derive(Clone)]
enum Renewal {
    /// A new session cookie, and the refresh token it holds where the issuer gave a new one.
    Renewed {
        sealed: String,
        max_age: i64,
        refresh_token: Option<String>,
    },
    /// The issuer refused the refresh token.
    Refused,
}

/// Why a refresh token's use gave nothing to keep.
enum NotRenewed {
    /// The issuer could not be reached, or the session could not be sealed.
    Unavailable,
    /// Signing out asked only to wait for a use already running.
    NotRunning,
}

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

impl Refreshes {
    /// The use of the refresh token with `digest` that started within [`REFRESH_MEMORY`] of
    /// `now`, started here where there is none.
    fn entry(&self, digest: [u8; 32], now: i64) -> Arc<Refreshing> {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.retain(|_, refreshing| refreshing.started_at + REFRESH_MEMORY > now);
        Arc::clone(kept.entry(digest).or_insert_with(|| {
            Arc::new(Refreshing {
                started_at: now,
                outcome: OnceCell::new(),
            })
        }))
    }

    /// Forgets the use of the refresh token with `digest`, and gives it back.
    fn forget(&self, digest: &[u8; 32]) -> Option<Arc<Refreshing>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(digest)
    }

    /// Forgets every use whose outcome holds `refresh_token`, so that a cookie it replaced is not
    /// answered with that outcome again.
    fn forget_giving(&self, refresh_token: &str) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|_, refreshing| {
                !matches!(
                    refreshing.outcome.get(),
                    Some(Renewal::Renewed { refresh_token: Some(given), .. }) if given == refresh_token
                )
            });
    }
}

/// Renews the session where its access token is about to expire, using its refresh token once.
async fn refresh(State(web): State<Arc<Web>>, headers: HeaderMap) -> Response {
    if !same_origin(&web, &headers) {
        return text(
            StatusCode::FORBIDDEN,
            "the request's origin is not this one",
        );
    }
    let session = match current(&web, &headers).await {
        Ok(session) => session,
        Err(none) => return none.into_response(),
    };
    let now = web.clock.now();
    if session.expires_at - now > REFRESH_MARGIN {
        return StatusCode::NO_CONTENT.into_response();
    }
    let Some(refresh_token) = session.refresh_token.clone() else {
        return signed_out();
    };
    let refreshing = web.refreshes.entry(digest(&refresh_token), now);
    // The use runs to its end apart from the request, so that a browser that goes away mid-way
    // does not leave the next request to use the same refresh token again.
    let using = {
        let web = Arc::clone(&web);
        tokio::spawn(async move {
            refreshing
                .outcome
                .get_or_try_init(|| renew(&web, session, refresh_token))
                .await
                .cloned()
        })
    };
    let outcome = using.await.unwrap_or(Err(NotRenewed::Unavailable));
    match outcome {
        Ok(Renewal::Renewed {
            sealed, max_age, ..
        }) => (
            StatusCode::NO_CONTENT,
            [(
                header::SET_COOKIE,
                set_cookie(SESSION_COOKIE, &sealed, max_age),
            )],
        )
            .into_response(),
        Ok(Renewal::Refused) => signed_out(),
        Err(NotRenewed::Unavailable | NotRenewed::NotRunning) => {
            text(StatusCode::BAD_GATEWAY, "the issuer could not be reached")
        }
    }
}

/// Uses `refresh_token` once at the issuer for a new session in place of `session`.
async fn renew(web: &Web, session: Session, refresh_token: String) -> Result<Renewal, NotRenewed> {
    let tokens = match web.issuer.refresh(&refresh_token).await {
        Ok(tokens) => tokens,
        Err(GrantError::Refused) => return Ok(Renewal::Refused),
        Err(GrantError::Unavailable(error)) => {
            tracing::warn!(%error, "using a refresh token failed");
            return Err(NotRenewed::Unavailable);
        }
    };
    let Some(expires_at) = web.issuer.verify_access_token(&tokens.access_token).await else {
        tracing::warn!("a refresh answered an access token that is not taken");
        return Ok(Renewal::Refused);
    };
    let renewed = Session {
        access_token: tokens.access_token,
        expires_at,
        refresh_token: tokens.refresh_token.clone().or(Some(refresh_token)),
        ..session
    };
    let sealed = seal_session(web, &renewed)
        .await
        .map_err(|_| NotRenewed::Unavailable)?;
    Ok(Renewal::Renewed {
        sealed,
        max_age: renewed.ends_at.saturating_sub(web.clock.now()),
        refresh_token: tokens.refresh_token,
    })
}

/// Signs out: forgets what this server kept for the session's refresh token, revokes it, and the
/// one a refresh running with it receives, at the issuer, and clears the cookie.
async fn logout(State(web): State<Arc<Web>>, headers: HeaderMap) -> Response {
    if !same_origin(&web, &headers) {
        return text(
            StatusCode::FORBIDDEN,
            "the request's origin is not this one",
        );
    }
    if let Ok(Session {
        refresh_token: Some(refresh_token),
        ..
    }) = current(&web, &headers).await
    {
        if let Some(refreshing) = web.refreshes.forget(&digest(&refresh_token)) {
            let outcome = refreshing
                .outcome
                .get_or_try_init(|| async { Err(NotRenewed::NotRunning) })
                .await;
            if let Ok(Renewal::Renewed {
                refresh_token: Some(renewed),
                ..
            }) = outcome
            {
                web.issuer.revoke(renewed).await;
            }
        }
        web.refreshes.forget_giving(&refresh_token);
        web.issuer.revoke(&refresh_token).await;
    }
    (
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, clear_cookie(SESSION_COOKIE))],
    )
        .into_response()
}

#[derive(Serialize)]
struct SessionView<'a> {
    name: &'a str,
    ends_at: i64,
    expires_at: i64,
    garam_url: Option<&'a str>,
}

/// What the top bar reads: the name to show, when the session ends and garam's link; and when
/// the access token expires, which the app refreshes ahead of.
async fn session(State(web): State<Arc<Web>>, headers: HeaderMap) -> Response {
    match current(&web, &headers).await {
        Ok(session) => axum::Json(SessionView {
            name: &session.name,
            ends_at: session.ends_at,
            expires_at: session.expires_at,
            garam_url: web.garam.as_deref(),
        })
        .into_response(),
        Err(none) => none.into_response(),
    }
}

/// The segments of `path`, a path as the request wrote it, where it is in normal form: no empty
/// segment, no `.` or `..`, no `\`, which a URL parser reads as `/`, and no percent-encoded
/// `/`, `\` or `.`.
fn normal_segments(path: &str) -> Option<Vec<&str>> {
    let segments: Vec<&str> = path.split('/').collect();
    let normal = segments.iter().all(|segment| {
        let lower = segment.to_ascii_lowercase();
        !segment.is_empty()
            && *segment != "."
            && *segment != ".."
            && !segment.contains('\\')
            && !lower.contains("%2f")
            && !lower.contains("%5c")
            && !lower.contains("%2e")
    });
    normal.then_some(segments)
}

/// `segment` with its percent-encoded bytes decoded, so that `r%75nner` reads `runner`.
fn percent_decoded(segment: &str) -> String {
    let mut decoded = Vec::with_capacity(segment.len());
    let mut rest = segment.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        let escaped = (byte == b'%')
            .then(|| tail.get(..2))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(value) => {
                decoded.push(value);
                rest = tail.get(2..).unwrap_or_default();
            }
            None => {
                decoded.push(byte);
                rest = tail;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// The request's path after `prefix`, as it wrote it, where it is in normal form.
fn path_under<'a>(request: &'a Request, prefix: &str) -> Option<(&'a str, Vec<&'a str>)> {
    let path = request.uri().path().strip_prefix(prefix)?;
    normal_segments(path).map(|segments| (path, segments))
}

/// The URL of `/v1/<path>` under `api` with `query`, where the URL as parsed names that path
/// letter for letter; none where parsing it would send the request elsewhere.
pub(super) fn api_url(api: &str, path: &str, query: Option<&str>) -> Option<reqwest::Url> {
    let url = match query {
        Some(query) => format!("{api}/v1/{path}?{query}"),
        None => format!("{api}/v1/{path}"),
    };
    let base = reqwest::Url::parse(api).ok()?;
    let intended = format!("{}/v1/{path}", base.path().trim_end_matches('/'));
    reqwest::Url::parse(&url)
        .ok()
        .filter(|parsed| parsed.path() == intended)
}

/// Forwards `/web/api/<path>` to `/v1/<path>` with the person's token.
async fn forward(State(web): State<Arc<Web>>, request: Request) -> Response {
    let method = request.method().clone();
    if method != Method::GET && method != Method::HEAD && !same_origin(&web, request.headers()) {
        return text(
            StatusCode::FORBIDDEN,
            "the request's origin is not this one",
        );
    }
    let Some((path, segments)) = path_under(&request, "/web/api/") else {
        return text(StatusCode::NOT_FOUND, "no such route");
    };
    if segments
        .first()
        .is_none_or(|first| UNFORWARDED.contains(&percent_decoded(first).as_str()))
    {
        return text(StatusCode::NOT_FOUND, "no such route");
    }
    let Some(url) = api_url(&web.api, path, request.uri().query()) else {
        return text(StatusCode::NOT_FOUND, "no such route");
    };
    let session = match current(&web, request.headers()).await {
        Ok(session) => session,
        Err(none) => return none.into_response(),
    };
    let mut forwarded = web
        .http
        .request(method, url)
        .bearer_auth(&session.access_token);
    for name in &FORWARDED_REQUEST {
        for value in request.headers().get_all(name) {
            forwarded = forwarded.header(name, value);
        }
    }
    let body = match axum::body::to_bytes(request.into_body(), DEFAULT_BODY_SIZE.get()).await {
        Ok(body) => body,
        Err(_) => return text(StatusCode::PAYLOAD_TOO_LARGE, "the body is too large"),
    };
    match forwarded.body(body).send().await {
        Ok(answer) => handed_back(answer).await,
        Err(error) => {
            tracing::warn!(error = %error.without_url(), "forwarding to the API failed");
            text(StatusCode::BAD_GATEWAY, "the API could not be reached")
        }
    }
}

/// The API's `answer`, with its status, body and the headers handed back, and no other. One
/// without `Cache-Control` is marked `no-store`, since it may hold a signed download URL.
async fn handed_back(answer: reqwest::Response) -> Response {
    let status = answer.status();
    let mut headers = HeaderMap::new();
    for name in &FORWARDED_ANSWER {
        for value in answer.headers().get_all(name) {
            headers.append(name, value.clone());
        }
    }
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    match answer.bytes().await {
        Ok(body) => (status, headers, body).into_response(),
        Err(error) => {
            tracing::warn!(error = %error.without_url(), "reading the API's answer failed");
            text(StatusCode::BAD_GATEWAY, "the API's answer was cut off")
        }
    }
}

/// What `/v1`'s file route answers that the role reads.
#[derive(Deserialize)]
struct File {
    chunked: bool,
    download: Grant,
}

#[derive(Deserialize)]
struct Grant {
    url: String,
    headers: Vec<GrantHeader>,
}

#[derive(Deserialize)]
struct GrantHeader {
    name: String,
    value: String,
}

/// Hands on a file's content, up to [`CONTENT_LIMIT`], as plain text: asks `/v1` for the file
/// and fetches the download URL its answer gives, and no other.
async fn content(State(web): State<Arc<Web>>, request: Request) -> Response {
    let Some((path, segments)) = path_under(&request, "/web/content/") else {
        return text(StatusCode::NOT_FOUND, "no such route");
    };
    if !matches!(segments.as_slice(), ["orgs", _, "repos", _, "files", _, ..]) {
        return text(StatusCode::NOT_FOUND, "no such route");
    }
    let Some(url) = api_url(&web.api, path, request.uri().query()) else {
        return text(StatusCode::NOT_FOUND, "no such route");
    };
    let session = match current(&web, request.headers()).await {
        Ok(session) => session,
        Err(none) => return none.into_response(),
    };
    let answer = web
        .http
        .get(url)
        .bearer_auth(&session.access_token)
        .header(header::ACCEPT, "application/json")
        .send()
        .await;
    let answer = match answer {
        Ok(answer) if answer.status().is_success() => answer,
        Ok(answer) => return handed_back(answer).await,
        Err(error) => {
            tracing::warn!(error = %error.without_url(), "asking the API for a file failed");
            return text(StatusCode::BAD_GATEWAY, "the API could not be reached");
        }
    };
    let Ok(file) = answer.json::<File>().await else {
        return text(StatusCode::BAD_GATEWAY, "the API's answer is not a file");
    };
    if file.chunked {
        return text(
            StatusCode::PAYLOAD_TOO_LARGE,
            "the file is too large to view",
        );
    }
    match fetched(&web, &file.download).await {
        Ok(Some(bytes)) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
                (header::CACHE_CONTROL, "private, no-store"),
            ],
            bytes,
        )
            .into_response(),
        Ok(None) => text(
            StatusCode::PAYLOAD_TOO_LARGE,
            "the file is too large to view",
        ),
        Err(StoreUnread) => text(
            StatusCode::BAD_GATEWAY,
            "the object store could not be read",
        ),
    }
}

/// The object store did not answer a download with its content.
struct StoreUnread;

/// The content `grant` downloads, none where it is larger than [`CONTENT_LIMIT`].
async fn fetched(web: &Web, grant: &Grant) -> Result<Option<Bytes>, StoreUnread> {
    let unavailable = || StoreUnread;
    let mut request = web.http.get(&grant.url);
    for header in &grant.headers {
        request = request.header(&header.name, &header.value);
    }
    let mut answer = request.send().await.map_err(|error| {
        tracing::warn!(error = %error.without_url(), "reading a file from the object store failed");
        unavailable()
    })?;
    if answer.status() != StatusCode::OK {
        tracing::warn!(status = %answer.status(), "the object store refused a download");
        return Err(unavailable());
    }
    let mut content = Vec::new();
    while let Some(chunk) = answer.chunk().await.map_err(|_| unavailable())? {
        if content.len() + chunk.len() > CONTENT_LIMIT {
            return Ok(None);
        }
        content.extend_from_slice(&chunk);
    }
    Ok(Some(Bytes::from(content)))
}

/// The media type of a built file, by its extension.
fn media_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, extension)| extension) {
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("woff2") => "font/woff2",
        Some("json" | "map") => "application/json",
        Some("ico") => "image/x-icon",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// A file of the built app's `assets/`, which never changes under its name.
async fn asset(State(web): State<Arc<Web>>, request: Request) -> Response {
    let Some((path, _)) = path_under(&request, "/assets/").filter(|(path, _)| !path.contains('%'))
    else {
        return text(StatusCode::NOT_FOUND, "no such file");
    };
    match tokio::fs::read(web.root.join("assets").join(path)).await {
        Ok(bytes) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, media_type(path)),
                (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            ],
            Body::from(bytes),
        )
            .into_response(),
        Err(_) => text(StatusCode::NOT_FOUND, "no such file"),
    }
}

/// The app's `index.html` for any other path, so that the app draws the screen the path names;
/// a path under `/auth/` or `/web/` that no route takes is 404.
async fn page(State(web): State<Arc<Web>>, request: Request) -> Response {
    let path = request.uri().path();
    if path.starts_with("/auth/") || path.starts_with("/web/") {
        return text(StatusCode::NOT_FOUND, "no such route");
    }
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return text(
            StatusCode::METHOD_NOT_ALLOWED,
            "the app's pages are read with GET",
        );
    }
    match tokio::fs::read(web.root.join("index.html")).await {
        Ok(bytes) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            Body::from(bytes),
        )
            .into_response(),
        Err(error) => {
            tracing::warn!(%error, "reading the app's index.html failed");
            text(StatusCode::SERVICE_UNAVAILABLE, "the app is not installed")
        }
    }
}
