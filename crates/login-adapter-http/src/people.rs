//! The admins' page: the people, inviting one, and suspending one or ending their suspension.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use login::domain::people::person::Person;
use login::domain::provider::id::Subject;
use login::port::driving::people::accounts::PeopleError;

use crate::form::Form;
use crate::pages::{escape, failed, form, page, see_other};
use crate::sign_in::{Next, bad_form, session};
use crate::{INVITATION_PATH, LoginRoutes};

/// The admins' page.
pub(crate) const PEOPLE_PATH: &str = "/people";

/// The admins' page, for an admin.
pub(crate) async fn show(State(routes): State<Arc<LoginRoutes>>, headers: HeaderMap) -> Response {
    people_page(&routes, &headers, StatusCode::OK, "").await
}

/// `person` as a row of the admins' page, with the form that suspends them or ends their
/// suspension.
fn person_row(person: &Person) -> String {
    let subject = person.subject.to_string();
    let (standing, action, label) = if person.suspended {
        ("Suspended", "/people/unsuspend", "End the suspension")
    } else {
        ("", "/people/suspend", "Suspend")
    };
    format!(
        "<tr><td>{}</td><td><code>{}</code></td><td>{}</td><td>{standing}</td><td>{}</td></tr>",
        escape(person.name.as_str()),
        escape(&subject),
        if person.admin { "Admin" } else { "" },
        form(action, &[("subject", &subject)], "", label),
    )
}

/// The admins' page with `notice`, HTML its caller escaped, above it, for an admin, or the answer
/// to whoever else asks.
async fn people_page(
    routes: &LoginRoutes,
    headers: &HeaderMap,
    status: StatusCode,
    notice: &str,
) -> Response {
    let token = session(headers).unwrap_or_default();
    let people = match routes.people.list(token, (routes.clock)()).await {
        Ok(people) => people,
        Err(PeopleError::NotSignedIn) => {
            return see_other(&Next::of(Some(PEOPLE_PATH)).sign_in());
        }
        Err(PeopleError::NotAdmin) => return not_admin(),
        Err(
            error @ (PeopleError::NotRecent
            | PeopleError::InvalidName(_)
            | PeopleError::UnknownInvitation
            | PeopleError::UnknownPerson
            | PeopleError::UnknownCode
            | PeopleError::TooManyAttempts
            | PeopleError::Entropy
            | PeopleError::Store(_)),
        ) => return failed(&error),
    };
    let rows: String = people.iter().map(person_row).collect();
    let invite = form(
        "/people/invitations",
        &[],
        "<p><label>Name <input name=\"name\" maxlength=\"100\" required></label></p><p><label><input type=\"checkbox\" name=\"admin\" value=\"yes\"> An admin</label></p>",
        "Invite",
    );
    page(
        status,
        "People",
        &format!(
            "{notice}<p>A suspended person is signed out at once, their device sign-ins are revoked, and they sign in by nothing until the suspension ends; then they sign in again with a passkey they had or a recovery code.</p><table><thead><tr><th>Name</th><th>Subject</th><th>Role</th><th>Standing</th><th></th></tr></thead><tbody>{rows}</tbody></table><h2>Invite a person</h2>{invite}"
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
async fn refused(
    routes: &LoginRoutes,
    headers: &HeaderMap,
    error: &PeopleError,
    notice: &str,
) -> Response {
    let (status, notice) = match error {
        PeopleError::NotSignedIn => return see_other(&Next::of(Some(PEOPLE_PATH)).sign_in()),
        PeopleError::NotAdmin => return not_admin(),
        PeopleError::InvalidName(_) => (
            StatusCode::BAD_REQUEST,
            "<p role=\"alert\">A name is 1 to 100 characters, with no control character and no space at either end.</p>",
        ),
        PeopleError::UnknownPerson => (StatusCode::NOT_FOUND, notice),
        PeopleError::NotRecent
        | PeopleError::UnknownInvitation
        | PeopleError::UnknownCode
        | PeopleError::TooManyAttempts
        | PeopleError::Entropy
        | PeopleError::Store(_) => return failed(error),
    };
    people_page(routes, headers, status, notice).await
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
                &routes,
                &headers,
                StatusCode::BAD_REQUEST,
                "<p role=\"alert\">The admin box is ticked or not.</p>",
            )
            .await;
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
        Err(error) => refused(&routes, &headers, &error, "").await,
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
            routes,
            headers,
            StatusCode::BAD_REQUEST,
            "<p role=\"alert\">A subject is a UUID, as the list shows it.</p>",
        )
        .await;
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
        Ok(()) => {
            let notice =
                format!("<p role=\"status\">The person <code>{subject}</code> is {done}.</p>");
            people_page(routes, headers, StatusCode::OK, &notice).await
        }
        Err(error) => {
            let notice =
                format!("<p role=\"alert\">No person has the subject <code>{subject}</code>.</p>");
            refused(routes, headers, &error, &notice).await
        }
    }
}
