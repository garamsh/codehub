//! The device verification page (RFC 8628, section 3.3): a signed-in person types, or follows a
//! link that fills in, the user code a device shows; the page then shows which client asks for
//! what under that code, and only there is it approved or denied (issue #470, lead decision of
//! 2026-12-27).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse as _, Response};
use login::domain::provider::device::DeviceRequest;
use login::port::driving::people::accounts::PeopleError;

use crate::form::{Form, query};
use crate::pages::{escape, failed, page, see_other};
use crate::sign_in::{Next, bad_form, session};
use crate::{DEVICE_VERIFICATION_PATH, LoginRoutes};

/// The page asking for the user code, filled in where the link carried one.
pub(crate) async fn show(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let user_code = query(&uri)
        .as_ref()
        .and_then(|form| form.get("user_code").map(str::to_owned))
        .unwrap_or_default();
    let here = format!(
        "{DEVICE_VERIFICATION_PATH}?user_code={}",
        form_urlencoded::byte_serialize(user_code.as_bytes()).collect::<String>()
    );
    if let Err(away) = crate::account::person(&routes, &headers, &here).await {
        return away.into_response();
    }
    code_page(StatusCode::OK, &user_code, "")
}

/// The form asking for the user code, filled in with `user_code`, with `notice`, HTML its caller
/// escaped, above it.
fn code_page(status: StatusCode, user_code: &str, notice: &str) -> Response {
    page(
        status,
        "Sign in on a device",
        &format!(
            "{notice}<form method=\"post\" action=\"{DEVICE_VERIFICATION_PATH}\"><p><label>The code your device shows <input name=\"user_code\" value=\"{}\" autocomplete=\"off\" required></label></p><button type=\"submit\">Continue</button></form>",
            escape(user_code)
        ),
    )
}

/// The page showing what `request` asks, approved or denied there.
fn decision_page(request: &DeviceRequest) -> Response {
    let user_code = request.user_code.to_string();
    page(
        StatusCode::OK,
        "Sign in on a device",
        &format!(
            "<p>The client <code>{}</code> asks to act as you with the scope <code>{}</code>, on a device showing the code <strong>{}</strong>.</p><p>Approve only where a device of yours shows that code now.</p><form method=\"post\" action=\"{DEVICE_VERIFICATION_PATH}\"><input type=\"hidden\" name=\"user_code\" value=\"{}\"><button type=\"submit\" name=\"decision\" value=\"approve\">Approve</button> <button type=\"submit\" name=\"decision\" value=\"deny\">Deny</button></form>",
            escape(request.client_id.as_str()),
            escape(&request.scope.to_string()),
            escape(&user_code),
            escape(&user_code)
        ),
    )
}

/// The answer to a refused or failed lookup or decision on `user_code`.
fn refused(error: &PeopleError, user_code: &str) -> Response {
    match error {
        PeopleError::NotSignedIn => see_other(&Next::of(Some(DEVICE_VERIFICATION_PATH)).sign_in()),
        PeopleError::UnknownCode => code_page(
            StatusCode::BAD_REQUEST,
            user_code,
            "<p role=\"alert\">No device is waiting for that code, or it expired. Check the code the device shows.</p>",
        ),
        PeopleError::TooManyAttempts => code_page(
            StatusCode::TOO_MANY_REQUESTS,
            user_code,
            "<p role=\"alert\">Too many codes were tried lately. Try again in ten minutes.</p>",
        ),
        PeopleError::NotRecent
        | PeopleError::NotAdmin
        | PeopleError::InvalidName(_)
        | PeopleError::UnknownInvitation
        | PeopleError::UnknownPerson
        | PeopleError::Entropy
        | PeopleError::Store(_) => failed(error),
    }
}

/// Shows what the user code the form carries asks, or, where the form carries a decision too,
/// records the signed-in person's decision on it.
pub(crate) async fn decide(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(form) = Form::parse(&body) else {
        return bad_form();
    };
    let user_code = form.get("user_code").unwrap_or_default();
    let token = session(&headers).unwrap_or_default();
    let now = (routes.clock)();
    let approve = match form.get("decision") {
        Some("approve") => true,
        Some("deny") => false,
        None => {
            return match routes.people.device_request(token, user_code, now).await {
                Ok(request) => decision_page(&request),
                Err(error) => refused(&error, user_code),
            };
        }
        Some(_) => {
            return code_page(
                StatusCode::BAD_REQUEST,
                user_code,
                "<p role=\"alert\">Choose Approve or Deny.</p>",
            );
        }
    };
    match routes
        .people
        .decide_device(token, user_code, approve, now)
        .await
    {
        Ok(()) if approve => page(
            StatusCode::OK,
            "Device approved",
            "<p>The device is signed in. You can close this page and go back to it.</p>",
        ),
        Ok(()) => page(
            StatusCode::OK,
            "Device denied",
            "<p>The device was not signed in.</p>",
        ),
        Err(error) => refused(&error, user_code),
    }
}
