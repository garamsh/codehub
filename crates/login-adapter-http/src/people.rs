//! The admins' page: inviting a person, and suspending one or ending their suspension.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse as _, Response};
use login::domain::provider::id::Subject;
use login::port::driving::people::accounts::PeopleError;

use crate::LoginRoutes;
use crate::account::person;
use crate::form::Form;
use crate::invitation::INVITATION_PATH;
use crate::pages::{escape, failed, form, page, see_other};
use crate::sign_in::{Next, bad_form, session};

/// The admins' page.
pub(crate) const PEOPLE_PATH: &str = "/people";

/// The admins' page, for an admin.
pub(crate) async fn show(State(routes): State<Arc<LoginRoutes>>, headers: HeaderMap) -> Response {
    match person(&routes, &headers, PEOPLE_PATH).await {
        Ok(person) if person.admin => people_page(StatusCode::OK, ""),
        Ok(_) => not_admin(),
        Err(away) => away.into_response(),
    }
}

/// The admins' page with `notice`, HTML its caller escaped, above it.
fn people_page(status: StatusCode, notice: &str) -> Response {
    let invite = form(
        "/people/invitations",
        &[],
        "<p><label>Name <input name=\"name\" maxlength=\"100\" required></label></p><p><label><input type=\"checkbox\" name=\"admin\" value=\"yes\"> An admin</label></p>",
        "Invite",
    );
    let subject = "<p><label>Subject <input name=\"subject\" required></label></p>";
    let suspend = form("/people/suspend", &[], subject, "Suspend");
    let unsuspend = form("/people/unsuspend", &[], subject, "End the suspension");
    page(
        status,
        "People",
        &format!(
            "{notice}<h2>Invite a person</h2>{invite}<h2>Suspend a person</h2><p>A suspended person is signed out at once, their device sign-ins are revoked, and they sign in by nothing until the suspension ends; then they sign in again with a recovery code.</p>{suspend}{unsuspend}"
        ),
    )
}

/// The page answering a person who is not an admin.
fn not_admin() -> Response {
    page(
        StatusCode::FORBIDDEN,
        "Admins only",
        "<p>Only an admin may invite and suspend people.</p>",
    )
}

/// The answer to a refused or failed people operation, where it has no answer of its own.
fn refused(error: &PeopleError, notice: &str) -> Response {
    match error {
        PeopleError::NotSignedIn => see_other(&Next::of(Some(PEOPLE_PATH)).sign_in()),
        PeopleError::NotAdmin => not_admin(),
        PeopleError::InvalidName(_) => people_page(
            StatusCode::BAD_REQUEST,
            "<p role=\"alert\">A name is 1 to 100 characters, with no control character and no space at either end.</p>",
        ),
        PeopleError::UnknownPerson => people_page(StatusCode::NOT_FOUND, notice),
        PeopleError::UnknownInvitation
        | PeopleError::UnknownCode
        | PeopleError::TooManyAttempts
        | PeopleError::Entropy
        | PeopleError::Store(_) => failed(error),
    }
}

/// Invites the person the form names: the page shows the invitation's link, once.
pub(crate) async fn invite(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(form) = Form::parse(&body) else {
        return bad_form();
    };
    let admin = match form.get("admin") {
        Some("yes") => true,
        None => false,
        Some(_) => {
            return people_page(
                StatusCode::BAD_REQUEST,
                "<p role=\"alert\">The admin box is ticked or not.</p>",
            );
        }
    };
    let token = session(&headers).unwrap_or_default();
    let name = form.get("name").unwrap_or_default();
    match routes
        .people
        .invite(token, name, admin, (routes.clock)())
        .await
    {
        Ok(invitation) => {
            let link = routes
                .issuer
                .url(&format!("{INVITATION_PATH}?token={}", invitation.as_str()));
            page(
                StatusCode::OK,
                "Invitation made",
                &format!(
                    "<p>Send this link to {} yourself; it is not shown again, and it can be used once, before it expires.</p><p><code>{}</code></p><p><a href=\"{PEOPLE_PATH}\">Back to people</a></p>",
                    escape(name),
                    escape(&link)
                ),
            )
        }
        Err(error) => refused(&error, ""),
    }
}

/// The subject the form names, if it names one.
fn subject_of(form: &Form) -> Option<Subject> {
    form.get("subject")
        .and_then(|written| written.trim().parse().ok())
}

/// What a change of standing was asked for.
#[derive(Clone, Copy)]
enum Change {
    Suspend,
    Unsuspend,
}

/// Suspends the person the form names.
pub(crate) async fn suspend(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    change(&routes, &headers, &body, Change::Suspend).await
}

/// Ends the suspension of the person the form names.
pub(crate) async fn unsuspend(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    change(&routes, &headers, &body, Change::Unsuspend).await
}

/// Makes `change` to the standing of the person the form in `body` names.
async fn change(
    routes: &LoginRoutes,
    headers: &HeaderMap,
    body: &Bytes,
    change: Change,
) -> Response {
    let Some(form) = Form::parse(body) else {
        return bad_form();
    };
    let Some(subject) = subject_of(&form) else {
        return people_page(
            StatusCode::BAD_REQUEST,
            "<p role=\"alert\">A subject is a UUID, as a person's account page shows it.</p>",
        );
    };
    let token = session(headers).unwrap_or_default();
    let now = (routes.clock)();
    let (made, done) = match change {
        Change::Suspend => (
            routes.people.suspend(token, &subject, now).await,
            "suspended",
        ),
        Change::Unsuspend => (
            routes.people.unsuspend(token, &subject, now).await,
            "no longer suspended",
        ),
    };
    let subject = escape(&subject.to_string());
    match made {
        Ok(()) => people_page(
            StatusCode::OK,
            &format!("<p role=\"status\">The person <code>{subject}</code> is {done}.</p>"),
        ),
        Err(error) => refused(
            &error,
            &format!("<p role=\"alert\">No person has the subject <code>{subject}</code>.</p>"),
        ),
    }
}
