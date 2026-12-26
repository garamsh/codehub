//! The authorization endpoint (RFC 6749, section 3.1; OpenID Connect Core 1.0, section 3.1.2): a
//! client sends a browser here, a person not signed in signs in and comes back, and the page shows
//! which client asks for what; only there is it approved or denied (issue #618).
//!
//! A request posted by a client's own page is refused as one of another origin, so a client sends
//! its request in the address.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse as _, Response};
use login::domain::provider::client::RedirectUri;
use login::domain::provider::scope::{Scope, ScopeValue};
use login::port::driving::people::accounts::SignedIn;
use login::port::driving::provider::authorization_flow::{
    AuthorizationError, AuthorizationRequest, CheckedAuthorization, Prompt, RedirectError,
};

use crate::form::{Form, query};
use crate::pages::{content_security_policy, escape, failed, page, see_other};
use crate::sign_in::{Next, bad_form, session};
use crate::{AUTHORIZATION_PATH, LoginRoutes};

/// The parameter that says when the module sent the person to sign in for the request, so that the
/// sign-in that answers its `prompt` or `max_age` is told from an earlier one. It is the module's
/// own; a client that sends it changes only what it asked itself.
pub(crate) const SENT_AT: &str = "signed_in_since";

/// The parameters carried through the sign-in and the page: those the module reads. Any other is
/// ignored (RFC 6749, section 3.1).
const PARAMETERS: [&str; 14] = [
    "response_type",
    "client_id",
    "redirect_uri",
    "scope",
    "state",
    "code_challenge",
    "code_challenge_method",
    "response_mode",
    "nonce",
    "prompt",
    "max_age",
    "request",
    "request_uri",
    SENT_AT,
];

/// The longest request carried, as the address it is written back to, in bytes: a sign-in returns
/// to it, encoded once more in an address of its own, which must stay within what browsers and
/// proxies take.
const REQUEST_MAX_BYTES: usize = 4 * 1024;

/// The parameters of `form` the module reads, in one order.
fn carried(form: &Form) -> Vec<(&'static str, &str)> {
    PARAMETERS
        .iter()
        .filter_map(|name| form.get(name).map(|value| (*name, value)))
        .collect()
}

/// The authorization endpoint's address with the parameters of `query` it reads, each at most
/// once, or `None` where one is repeated or the address is too long.
pub(crate) fn address(query: &str) -> Option<String> {
    written(&Form::parse(query.as_bytes())?, None)
}

/// The address of the request `form` carries, with [`SENT_AT`] as `sent_at` where given, or `None`
/// where it is too long.
fn written(form: &Form, sent_at: Option<i64>) -> Option<String> {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (name, value) in carried(form) {
        if name != SENT_AT || sent_at.is_none() {
            serializer.append_pair(name, value);
        }
    }
    if let Some(sent_at) = sent_at {
        serializer.append_pair(SENT_AT, &sent_at.to_string());
    }
    let address = format!("{AUTHORIZATION_PATH}?{}", serializer.finish());
    (address.len() <= REQUEST_MAX_BYTES).then_some(address)
}

/// When the person was sent to sign in for the request `form` carries, where they were.
pub(crate) fn sent_at(form: &Form) -> Option<i64> {
    form.get(SENT_AT).and_then(|written| written.parse().ok())
}

/// The request `form` carries.
fn request(form: &Form) -> AuthorizationRequest<'_> {
    AuthorizationRequest {
        response_type: form.get("response_type"),
        client_id: form.get("client_id"),
        redirect_uri: form.get("redirect_uri"),
        scope: form.get("scope"),
        state: form.get("state"),
        code_challenge: form.get("code_challenge"),
        code_challenge_method: form.get("code_challenge_method"),
        response_mode: form.get("response_mode"),
        nonce: form.get("nonce"),
        prompt: form.get("prompt"),
        max_age: form.get("max_age"),
        request: form.get("request"),
        request_uri: form.get("request_uri"),
    }
}

/// A redirect to the client at `uri` with `answer` and its `state` added to the query.
fn to_client(uri: &RedirectUri, state: Option<&str>, answer: &[(&str, &str)]) -> Response {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    serializer.extend_pairs(answer);
    if let Some(state) = state {
        serializer.append_pair("state", state);
    }
    let uri = uri.as_str();
    let separator = if uri.contains('?') { '&' } else { '?' };
    see_other(&format!("{uri}{separator}{}", serializer.finish()))
}

/// A redirect telling the client at `uri` that its request is refused with `error`.
fn refusal(uri: &RedirectUri, state: Option<&str>, error: RedirectError) -> Response {
    let mut answer = vec![("error", error.code())];
    if let Some(description) = error.description() {
        answer.push(("error_description", description));
    }
    to_client(uri, state, &answer)
}

/// A page refusing a request that names no place known to be the client's to send the refusal to.
fn refused(reason: &str) -> Response {
    page(
        StatusCode::BAD_REQUEST,
        "This request cannot be answered",
        &format!("<p role=\"alert\">{}</p>", escape(reason)),
    )
}

/// The request `form` carries, checked, and the person to answer it, or the answer to send instead:
/// a refusal, or the sign-in that comes back to the request.
async fn admitted(
    routes: &LoginRoutes,
    headers: &HeaderMap,
    form: &Form,
) -> Result<(CheckedAuthorization, SignedIn), Box<Response>> {
    let checked = match routes.authorization.check(&request(form)) {
        Ok(checked) => checked,
        Err(AuthorizationError::Redirect(redirected)) => {
            return Err(Box::new(refusal(
                &redirected.redirect_uri,
                redirected.state.as_deref(),
                redirected.error,
            )));
        }
        Err(AuthorizationError::UnknownClient) => {
            return Err(Box::new(refused(
                "The request names no client served here.",
            )));
        }
        Err(AuthorizationError::InvalidRedirectUri) => {
            return Err(Box::new(refused(
                "The request names no redirect URI its client registered.",
            )));
        }
    };
    let now = (routes.clock)();
    let signed_in = match session(headers) {
        Some(token) => routes
            .people
            .signed_in(token, now)
            .await
            .map_err(|error| Box::new(failed(&error)))?,
        None => None,
    };
    let sent_at = sent_at(form);
    let refuse = |error| {
        Err(Box::new(refusal(
            &checked.redirect_uri,
            checked.state.as_deref(),
            error,
        )))
    };
    match signed_in {
        Some(signed_in) if checked.takes_sign_in_at(signed_in.authenticated_at, sent_at, now) => {
            // Every request is shown to the person, so one that lets no page be shown is refused.
            if checked.prompt == Prompt::Nothing {
                return refuse(RedirectError::ConsentRequired);
            }
            Ok((checked, signed_in))
        }
        _ if checked.prompt == Prompt::Nothing => refuse(RedirectError::LoginRequired),
        _ => {
            // Told once, a sign-in since then answers the request however often the person comes
            // back. A time to come, which no sign-in is since, is taken as now.
            let asks_again = checked.prompt == Prompt::SignIn || checked.max_age.is_some();
            let sent_at = sent_at
                .map(|at| at.min(now))
                .or_else(|| asks_again.then_some(now));
            match written(form, sent_at) {
                Some(here) => Err(Box::new(see_other(&Next::of(Some(&here)).sign_in()))),
                None => Err(Box::new(refused("The request is too long."))),
            }
        }
    }
}

/// Shows the signed-in person which client asks for what.
pub(crate) async fn show(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let Some(form) = query(&uri) else {
        return refused("The request sends a parameter more than once.");
    };
    match admitted(&routes, &headers, &form).await {
        Ok((checked, signed_in)) => consent_page(&form, &checked, &signed_in),
        Err(answer) => *answer,
    }
}

/// What the scope `scope` lets a client do, as items of a list.
fn described(scope: &Scope) -> String {
    [
        (ScopeValue::OpenId, "know which account is yours"),
        (ScopeValue::Profile, "see your name"),
        (
            ScopeValue::OfflineAccess,
            "stay signed in as you after this sign-in ends",
        ),
    ]
    .iter()
    .filter(|(value, _)| scope.contains(*value))
    .map(|(value, meaning)| format!("<li><code>{}</code>: {meaning}</li>", value.name()))
    .collect()
}

/// The page showing what `checked`, the request `form` carries, asks of `signed_in`.
fn consent_page(form: &Form, checked: &CheckedAuthorization, signed_in: &SignedIn) -> Response {
    let hidden: String = carried(form)
        .iter()
        .map(|(name, value)| {
            format!(
                "<input type=\"hidden\" name=\"{name}\" value=\"{}\">",
                escape(value)
            )
        })
        .collect();
    let origin = checked.redirect_uri.origin();
    let mut answer = page(
        StatusCode::OK,
        "Approve a sign-in",
        &format!(
            "<p>The client <code>{}</code> asks to act as you, <strong>{}</strong>, in codehub.</p><ul>{}</ul><p>Your answer goes to <code>{}</code>.</p><form method=\"post\" action=\"{AUTHORIZATION_PATH}\">{hidden}<button type=\"submit\" name=\"decision\" value=\"approve\">Approve</button> <button type=\"submit\" name=\"decision\" value=\"deny\">Deny</button></form>",
            escape(checked.client_id.as_str()),
            escape(signed_in.person.name.as_str()),
            described(&checked.scope),
            escape(origin),
        ),
    );
    // The answer to the form redirects to the client, and a browser holds a form's redirects to
    // `form-action` too. A policy cannot name an IPv6 address, so its scheme is allowed instead.
    let to = match origin.split_once("://") {
        Some((scheme, authority)) if authority.starts_with('[') => format!("{scheme}:"),
        _ => origin.to_owned(),
    };
    match HeaderValue::from_str(&content_security_policy(&format!("'self' {to}"))) {
        Ok(policy) => {
            answer
                .headers_mut()
                .insert(header::CONTENT_SECURITY_POLICY, policy);
            answer
        }
        Err(error) => failed(&error),
    }
}

/// Records the signed-in person's decision on the request the form carries, checked again, and
/// sends the browser back to the client with the code or the refusal.
pub(crate) async fn decide(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(form) = Form::parse(&body) else {
        return bad_form();
    };
    let (checked, signed_in) = match admitted(&routes, &headers, &form).await {
        Ok(admitted) => admitted,
        Err(answer) => return *answer,
    };
    match form.get("decision") {
        Some("approve") => {}
        Some("deny") => {
            return refusal(
                &checked.redirect_uri,
                checked.state.as_deref(),
                RedirectError::AccessDenied,
            );
        }
        _ => return consent_page(&form, &checked, &signed_in),
    }
    match routes
        .authorization
        .approve(
            checked,
            signed_in.person.subject,
            signed_in.authenticated_at,
            (routes.clock)(),
        )
        .await
    {
        Ok(approved) => to_client(
            &approved.redirect_uri,
            approved.state.as_deref(),
            &[("code", approved.code.as_str())],
        )
        .into_response(),
        Err(error) => failed(&error),
    }
}
