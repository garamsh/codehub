//! The device verification page (RFC 8628, section 3.3): a signed-in person types, or follows a
//! link carrying, the user code a device shows, and approves or denies it.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse as _, Response};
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
    decision_page(StatusCode::OK, &user_code, "")
}

/// The form approving or denying `user_code`, with `notice`, HTML its caller escaped, above it.
fn decision_page(status: StatusCode, user_code: &str, notice: &str) -> Response {
    page(
        status,
        "Sign in on a device",
        &format!(
            "{notice}<p>Approve only a code that a device of yours shows you now: approving signs that device in as you.</p><form method=\"post\" action=\"{DEVICE_VERIFICATION_PATH}\"><p><label>Code <input name=\"user_code\" value=\"{}\" autocomplete=\"off\" required></label></p><button type=\"submit\" name=\"decision\" value=\"approve\">Approve</button> <button type=\"submit\" name=\"decision\" value=\"deny\">Deny</button></form>",
            escape(user_code)
        ),
    )
}

/// Records the signed-in person's decision on the user code the form carries.
pub(crate) async fn decide(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(form) = Form::parse(&body) else {
        return bad_form();
    };
    let user_code = form.get("user_code").unwrap_or_default();
    let approve = match form.get("decision") {
        Some("approve") => true,
        Some("deny") => false,
        Some(_) | None => {
            return decision_page(
                StatusCode::BAD_REQUEST,
                user_code,
                "<p role=\"alert\">Choose Approve or Deny.</p>",
            );
        }
    };
    let token = session(&headers).unwrap_or_default();
    match routes
        .people
        .decide_device(token, user_code, approve, (routes.clock)())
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
        Err(PeopleError::NotSignedIn) => {
            see_other(&Next::of(Some(DEVICE_VERIFICATION_PATH)).sign_in())
        }
        Err(PeopleError::UnknownCode) => decision_page(
            StatusCode::BAD_REQUEST,
            user_code,
            "<p role=\"alert\">No device is waiting for that code, or it expired. Check the code the device shows.</p>",
        ),
        Err(PeopleError::TooManyAttempts) => decision_page(
            StatusCode::TOO_MANY_REQUESTS,
            user_code,
            "<p role=\"alert\">Too many codes were tried lately. Try again in ten minutes.</p>",
        ),
        Err(
            error @ (PeopleError::NotAdmin
            | PeopleError::InvalidName(_)
            | PeopleError::UnknownInvitation
            | PeopleError::UnknownPerson
            | PeopleError::Entropy
            | PeopleError::Store(_)),
        ) => failed(&error),
    }
}
