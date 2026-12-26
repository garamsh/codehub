//! Accepting an invitation: its link opens a page that asks before it is used, since a link may be
//! opened by a mail scanner as well as by the person invited.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::Response;
use login::port::driving::people::accounts::PeopleError;

use crate::LoginRoutes;
use crate::account::codes_list;
use crate::form::{Form, query};
use crate::pages::{escape, failed, form, page};
use crate::sign_in::{ACCOUNT_PATH, bad_form, signed_in};

/// The invitation page; an invitation's link is this path with its token as `token`.
pub(crate) const INVITATION_PATH: &str = "/invitation";

/// The page that asks the person invited to accept.
pub(crate) async fn show(uri: Uri) -> Response {
    let token = query(&uri)
        .as_ref()
        .and_then(|form| form.get("token").map(str::to_owned));
    match token {
        Some(token) => page(
            StatusCode::OK,
            "You are invited",
            &form(
                INVITATION_PATH,
                &[("token", &token)],
                "<p>Accepting makes you an account here and shows your recovery codes once.</p>",
                "Accept the invitation",
            ),
        ),
        None => unknown(),
    }
}

/// Accepts the invitation whose token the form carries: the browser is signed in as the new person
/// and shown their recovery codes.
pub(crate) async fn accept(State(routes): State<Arc<LoginRoutes>>, body: Bytes) -> Response {
    let Some(form) = Form::parse(&body) else {
        return bad_form();
    };
    let token = form.get("token").unwrap_or_default();
    match routes.people.accept(token, (routes.clock)()).await {
        Ok(accepted) => signed_in(
            page(
                StatusCode::OK,
                "Welcome",
                &format!(
                    "<p>You are signed in as {}.</p>{}<p>Next, <a href=\"{ACCOUNT_PATH}\">register a passkey</a> to sign in with.</p>",
                    escape(accepted.person.name.as_str()),
                    codes_list(&accepted.recovery_codes)
                ),
            ),
            accepted.session.as_str(),
        ),
        Err(PeopleError::UnknownInvitation) => unknown(),
        Err(
            error @ (PeopleError::NotSignedIn
            | PeopleError::NotAdmin
            | PeopleError::InvalidName(_)
            | PeopleError::UnknownPerson
            | PeopleError::UnknownCode
            | PeopleError::TooManyAttempts
            | PeopleError::Entropy
            | PeopleError::Store(_)),
        ) => failed(&error),
    }
}

/// The page of a link with no invitation that can still be accepted.
fn unknown() -> Response {
    page(
        StatusCode::NOT_FOUND,
        "No such invitation",
        "<p>This invitation is unknown, used already or expired. Ask an admin for a new one.</p>",
    )
}
