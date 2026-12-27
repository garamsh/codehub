//! Signing in, with a passkey or a recovery code, and signing out.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use login::port::driving::passkey::ceremonies::PasskeyError;
use login::port::driving::people::accounts::PeopleError;
use serde_json::{Value, json};

use crate::authorization;
use crate::form::{Form, json, query, retry_after};
use crate::pages::{escape, failed, form, page, see_other};
use crate::people::PEOPLE_PATH;
use crate::session::{CEREMONY_COOKIE, SESSION_COOKIE, SameSite, clear_cookie, cookie, set_cookie};
use crate::webauthn;
use crate::{AUTHORIZATION_PATH, DEVICE_VERIFICATION_PATH, LoginRoutes};

/// The sign-in page.
pub(crate) const SIGN_IN_PATH: &str = "/sign-in";

/// Where the page signed into goes when the sign-in names nowhere else.
pub(crate) const ACCOUNT_PATH: &str = "/account";

/// The longest user code a sign-in carries back to the device page: a code as typed, with its
/// hyphens, is far shorter.
const USER_CODE_MAX_BYTES: usize = 32;

/// Where a sign-in returns to: one of the module's pages that send a browser to sign in first, so
/// that a link cannot send the person who signs in anywhere else (issue #470, lead decision of
/// 2026-12-27).
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Next(String);

/// The sign-in page's parameter that has it ask a browser signed in already. It only shows the
/// page: whether the sign-in is new enough is read from the session by what asked for it.
const AGAIN: &str = "again";

impl Next {
    /// `written` where it is the account page, the admins' page, or the device page with no query
    /// or with only a `user_code` of letters, digits and hyphens; the authorization endpoint with
    /// the parameters it reads, written again; [`ACCOUNT_PATH`] otherwise. The endpoint checks the
    /// request itself, so one it refuses is refused there.
    pub(crate) fn of(written: Option<&str>) -> Self {
        let authorization = written
            .and_then(|written| written.split_once('?'))
            .filter(|(path, _)| *path == AUTHORIZATION_PATH)
            .and_then(|(_, query)| authorization::address(query));
        if let Some(authorization) = authorization {
            return Self(authorization);
        }
        let known = written.filter(|written| {
            let (path, query) = written
                .split_once('?')
                .map_or((*written, None), |(path, query)| (path, Some(query)));
            match (path, query) {
                (ACCOUNT_PATH | PEOPLE_PATH | DEVICE_VERIFICATION_PATH, None) => true,
                (DEVICE_VERIFICATION_PATH, Some(query)) => {
                    query.strip_prefix("user_code=").is_some_and(|code| {
                        code.len() <= USER_CODE_MAX_BYTES
                            && code
                                .bytes()
                                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                    })
                }
                _ => false,
            }
        });
        Self(known.unwrap_or(ACCOUNT_PATH).to_owned())
    }

    /// The path to go to once signed in, with its query.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// The authorization request a sign-in that returns here is for, where it is for one.
    fn request(&self) -> Option<&str> {
        let (path, _) = self.0.split_once('?')?;
        (path == AUTHORIZATION_PATH).then_some(self.as_str())
    }

    /// The sign-in page's address that returns here.
    pub(crate) fn sign_in(&self) -> String {
        let encoded: String = form_urlencoded::byte_serialize(self.0.as_bytes()).collect();
        format!("{SIGN_IN_PATH}?next={encoded}")
    }

    /// The sign-in page's address that returns here and asks a person signed in already.
    pub(crate) fn sign_in_again(&self) -> String {
        format!("{}&{AGAIN}=1", self.sign_in())
    }
}

/// The session token the browser presents, if it presents one.
pub(crate) fn session(headers: &HeaderMap) -> Option<&str> {
    cookie(headers, SESSION_COOKIE)
}

/// `answer` with the browser told to keep `token` as its session.
pub(crate) fn signed_in(mut answer: Response, token: &str) -> Response {
    match set_cookie(SESSION_COOKIE, token, SameSite::Lax, None) {
        Some(value) => {
            answer.headers_mut().append(header::SET_COOKIE, value);
            answer
        }
        None => failed(&"a session token that is no cookie value"),
    }
}

/// The sign-in page, or where it returns to for a browser signed in already, unless it was
/// sent here to sign in again.
pub(crate) async fn show(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let form = query(&uri);
    let next = Next::of(form.as_ref().and_then(|form| form.get("next")));
    let again = form.is_some_and(|form| form.get(AGAIN).is_some());
    let mut notice = "";
    if let Some(token) = session(&headers) {
        match routes.people.signed_in(token, (routes.clock)()).await {
            Ok(Some(_)) if !again => return see_other(next.as_str()),
            Ok(Some(_)) => notice = "<p role=\"status\">Sign in again to go on.</p>",
            Ok(None) => {}
            Err(error) => return failed(&error),
        }
    }
    sign_in_page(StatusCode::OK, &next, notice)
}

/// The sign-in page returning to `next`, with `notice`, HTML its caller escaped, above it.
fn sign_in_page(status: StatusCode, next: &Next, notice: &str) -> Response {
    let next = next.as_str();
    let passkey = format!(
        "<p><button type=\"button\" data-passkey=\"sign-in\" data-next=\"{}\" data-status=\"passkey-status\">Sign in with a passkey</button></p><p id=\"passkey-status\" role=\"status\"></p>",
        escape(next)
    );
    let recovery = form(
        "/sign-in/recovery",
        &[("next", next)],
        "<p><label>Recovery code <input name=\"code\" autocomplete=\"one-time-code\" required></label></p>",
        "Sign in with a recovery code",
    );
    page(
        status,
        "Sign in",
        &format!("{notice}{passkey}<h2>Lost your passkey?</h2>{recovery}"),
    )
}

/// Signs in with the recovery code the form carries, counting the attempt against where the
/// request came from.
pub(crate) async fn recover(
    State(routes): State<Arc<LoginRoutes>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(form) = Form::parse(&body) else {
        return bad_form();
    };
    let next = Next::of(form.get("next"));
    let source = routes.trusted_proxies.source(peer.ip(), &headers);
    let code = form.get("code").unwrap_or_default();
    match routes
        .people
        .recover(code, source, next.request(), (routes.clock)())
        .await
    {
        Ok(token) => signed_in(see_other(next.as_str()), token.as_str()),
        Err(PeopleError::UnknownCode) => sign_in_page(
            StatusCode::BAD_REQUEST,
            &next,
            "<p role=\"alert\">That recovery code matches none kept, or it was used already.</p>",
        ),
        Err(PeopleError::TooManyAttempts) => sign_in_page(
            StatusCode::TOO_MANY_REQUESTS,
            &next,
            "<p role=\"alert\">Too many recovery codes were tried from here lately. Try again in a quarter of an hour.</p>",
        ),
        Err(
            error @ (PeopleError::NotSignedIn
            | PeopleError::NotRecent
            | PeopleError::NotAdmin
            | PeopleError::InvalidName(_)
            | PeopleError::UnknownInvitation
            | PeopleError::UnknownPerson
            | PeopleError::Entropy
            | PeopleError::Store(_)),
        ) => failed(&error),
    }
}

/// The answer to a form that could not be read.
pub(crate) fn bad_form() -> Response {
    page(
        StatusCode::BAD_REQUEST,
        "Refused",
        "<p>The form sent a field more than once.</p>",
    )
}

/// Starts a passkey sign-in, counted against where the request came from: the options for the
/// browser, and its token in a cookie of its own.
pub(crate) async fn begin_passkey(
    State(routes): State<Arc<LoginRoutes>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let source = routes.trusted_proxies.source(peer.ip(), &headers);
    let started = routes
        .passkeys
        .begin_sign_in(source, (routes.clock)())
        .await;
    match started {
        Ok(started) => {
            let mut answer = json(StatusCode::OK, &webauthn::request(&started.options));
            let lifetime = started.options.timeout;
            match set_cookie(
                CEREMONY_COOKIE,
                started.ceremony.as_str(),
                SameSite::Strict,
                Some(lifetime),
            ) {
                Some(value) => {
                    answer.headers_mut().append(header::SET_COOKIE, value);
                    answer
                }
                None => passkey_failed(&"a ceremony token that is no cookie value"),
            }
        }
        Err(error) => passkey_refused(&error),
    }
}

/// Finishes the passkey sign-in the browser's ceremony cookie names with the response it sent:
/// the browser is signed in and told where to go.
pub(crate) async fn finish_passkey(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return refused_json(StatusCode::BAD_REQUEST, "the response is not JSON");
    };
    let (Ok(response), Ok(next)) = (
        webauthn::assertion(&body),
        webauthn::text_member(&body, "next"),
    ) else {
        return unreadable();
    };
    let next = Next::of(Some(next));
    let ceremony = cookie(&headers, CEREMONY_COOKIE).unwrap_or_default();
    match routes
        .passkeys
        .finish_sign_in(ceremony, &response, next.request(), (routes.clock)())
        .await
    {
        Ok(token) => {
            let mut answer = signed_in(
                json(StatusCode::OK, &json!({ "redirect": next.as_str() })),
                token.as_str(),
            );
            if let Some(clear) = clear_cookie(CEREMONY_COOKIE) {
                answer.headers_mut().append(header::SET_COOKIE, clear);
            }
            answer
        }
        Err(error) => passkey_refused(&error),
    }
}

/// The answer to a response the passkey script sent that could not be read.
pub(crate) fn unreadable() -> Response {
    refused_json(
        StatusCode::BAD_REQUEST,
        "the response lacks a member, or one is not base64url",
    )
}

/// A JSON refusal the passkey script shows.
pub(crate) fn refused_json(status: StatusCode, message: &str) -> Response {
    json(status, &json!({ "error": message }))
}

/// A JSON failure, logged and not shown.
fn passkey_failed(failure: &dyn std::fmt::Display) -> Response {
    tracing::warn!(%failure, "the login module failed a passkey ceremony");
    refused_json(
        StatusCode::INTERNAL_SERVER_ERROR,
        "the sign-in service could not answer; try again later",
    )
}

/// The JSON answer to a passkey ceremony refused or failed.
pub(crate) fn passkey_refused(error: &PasskeyError) -> Response {
    match error {
        PasskeyError::NotSignedIn => refused_json(StatusCode::UNAUTHORIZED, "sign in first"),
        PasskeyError::NotRecent => refused_json(StatusCode::FORBIDDEN, &error.to_string()),
        PasskeyError::UnknownCeremony
        | PasskeyError::UnknownCredential
        | PasskeyError::CredentialTaken
        | PasskeyError::LastPasskey
        | PasskeyError::Refused(_) => refused_json(StatusCode::BAD_REQUEST, &error.to_string()),
        PasskeyError::TooManyRequests { window } => retry_after(
            refused_json(StatusCode::TOO_MANY_REQUESTS, &error.to_string()),
            *window,
        ),
        PasskeyError::Entropy | PasskeyError::Store(_) | PasskeyError::People(_) => {
            passkey_failed(error)
        }
    }
}

/// Ends the browser's session and forgets its cookie.
pub(crate) async fn sign_out(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
) -> Response {
    if let Some(token) = session(&headers)
        && let Err(error) = routes.people.sign_out(token).await
    {
        return failed(&error);
    }
    let mut answer = see_other(SIGN_IN_PATH);
    if let Some(clear) = clear_cookie(SESSION_COOKIE) {
        answer.headers_mut().append(header::SET_COOKIE, clear);
    }
    answer.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sign_in_returns_only_to_a_page_of_this_module_that_sends_one_to_sign_in() {
        for kept in [
            "/device?user_code=BCDF-GHJK",
            "/device?user_code=",
            "/device",
            "/account",
            "/people",
        ] {
            assert_eq!(Next::of(Some(kept)).as_str(), kept);
        }
        for replaced in [
            None,
            Some(""),
            Some("https://evil.example/"),
            Some("//evil.example/"),
            Some("/\\evil.example"),
            Some("/sign-out"),
            Some("/account/recovery-codes"),
            Some("/people?x=1"),
            Some("/device?user_code=BCDF&next=//evil.example"),
            Some("/device?user_code=%2F%2Fevil"),
            Some("/device?other=1"),
            Some("/devices"),
            Some("device"),
        ] {
            assert_eq!(Next::of(replaced).as_str(), ACCOUNT_PATH, "{replaced:?}");
        }
        assert_eq!(
            Next::of(Some(&format!(
                "/device?user_code={}",
                "B".repeat(USER_CODE_MAX_BYTES + 1)
            )))
            .as_str(),
            ACCOUNT_PATH
        );
    }

    #[test]
    fn a_sign_in_returns_to_an_authorization_request_with_only_the_parameters_it_reads() {
        assert_eq!(
            Next::of(Some(
                "/authorize?state=a%26b&evil=%2F%2Fx&client_id=codehub-web&scope=openid+profile"
            ))
            .as_str(),
            "/authorize?client_id=codehub-web&scope=openid+profile&state=a%26b"
        );
        for replaced in [
            "/authorize",
            "/authorize?state=a&state=b",
            "/authorized?state=a",
            "/authorize/?state=a",
            "//evil.example/authorize?state=a",
        ] {
            assert_eq!(
                Next::of(Some(replaced)).as_str(),
                ACCOUNT_PATH,
                "{replaced}"
            );
        }
        assert_eq!(
            Next::of(Some(&format!("/authorize?state={}", "a".repeat(4_096)))).as_str(),
            ACCOUNT_PATH
        );
    }

    #[test]
    fn the_sign_in_address_carries_where_it_returns_encoded() {
        assert_eq!(
            Next::of(Some("/device?user_code=BCDF-GHJK")).sign_in(),
            "/sign-in?next=%2Fdevice%3Fuser_code%3DBCDF-GHJK"
        );
        assert_eq!(
            Next::of(Some("/account")).sign_in_again(),
            "/sign-in?next=%2Faccount&again=1"
        );
    }
}
