//! The signed-in person's own page: who they are, their passkeys, registering, renaming and
//! deleting one, and getting new recovery codes. Registering, deleting and new codes take a person
//! who signed in lately; another signs in again first (issue #470, lead decision of 2026-12-26).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use login::domain::passkey::credential::{Credential, PasskeyName};
use login::domain::people::person::Person;
use login::domain::people::recovery_code::RecoveryCode;
use login::port::driving::passkey::ceremonies::PasskeyError;
use login::port::driving::people::accounts::PeopleError;
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::LoginRoutes;
use crate::form::{Form, json};
use crate::pages::{escape, failed, form, page, see_other};
use crate::people::PEOPLE_PATH;
use crate::sign_in::{
    ACCOUNT_PATH, Next, bad_form, passkey_refused, refused_json, session, unreadable,
};
use crate::webauthn;

/// Why a page found nobody signed in.
pub(crate) enum Away {
    /// The browser signs nobody in: it signs in first, then comes back to the path held.
    NotSignedIn(Next),
    /// The store failed.
    Failed(PeopleError),
}

impl IntoResponse for Away {
    fn into_response(self) -> Response {
        match self {
            Self::NotSignedIn(next) => see_other(&next.sign_in()),
            Self::Failed(error) => failed(&error),
        }
    }
}

/// The person the browser is signed in as, or why there is none, to come back to `here`.
pub(crate) async fn person(
    routes: &LoginRoutes,
    headers: &HeaderMap,
    here: &str,
) -> Result<Person, Away> {
    let signed_in = match session(headers) {
        Some(token) => routes.people.signed_in(token, (routes.clock)()).await,
        None => Ok(None),
    };
    match signed_in {
        Ok(Some(signed_in)) => Ok(signed_in.person),
        Ok(None) => Err(Away::NotSignedIn(Next::of(Some(here)))),
        Err(error) => Err(Away::Failed(error)),
    }
}

/// `/`, which is the account page.
pub(crate) async fn home() -> Response {
    see_other(ACCOUNT_PATH)
}

/// The account page.
pub(crate) async fn show(State(routes): State<Arc<LoginRoutes>>, headers: HeaderMap) -> Response {
    account_page(&routes, &headers, StatusCode::OK, "").await
}

/// The account page with `notice`, HTML its caller escaped, above it.
async fn account_page(
    routes: &LoginRoutes,
    headers: &HeaderMap,
    status: StatusCode,
    notice: &str,
) -> Response {
    let person = match person(routes, headers, ACCOUNT_PATH).await {
        Ok(person) => person,
        Err(away) => return away.into_response(),
    };
    let token = session(headers).unwrap_or_default();
    let passkeys = match routes.own_passkeys.list(token, (routes.clock)()).await {
        Ok(passkeys) => passkeys,
        Err(error) => return failed(&error),
    };
    let admin = if person.admin {
        format!("<p>You are an admin: <a href=\"{PEOPLE_PATH}\">invite and suspend people</a>.</p>")
    } else {
        String::new()
    };
    let passkeys = if passkeys.is_empty() {
        "<p>You have no passkey.</p>".to_owned()
    } else {
        let items: String = passkeys.iter().map(passkey_item).collect();
        format!("<ul>{items}</ul>")
    };
    let register = "<p><label>Name of the new passkey <input id=\"passkey-name\" maxlength=\"100\"></label></p><p><button type=\"button\" data-passkey=\"register\" data-name-field=\"passkey-name\" data-status=\"passkey-status\">Register a passkey</button></p><p id=\"passkey-status\" role=\"status\"></p>";
    let codes = form(
        "/account/recovery-codes",
        &[],
        "<p>New recovery codes replace every code you have now.</p>",
        "Get new recovery codes",
    );
    let sign_out = form("/sign-out", &[], "", "Sign out");
    page(
        status,
        "Your account",
        &format!(
            "{notice}<p>Signed in as {} (subject <code>{}</code>).</p>{admin}<p>To register or delete a passkey or get new recovery codes, you sign in again where you last did more than ten minutes ago.</p><h2>Passkeys</h2>{passkeys}{register}<h2>Recovery codes</h2>{codes}{sign_out}",
            escape(person.name.as_str()),
            escape(&person.subject.to_string())
        ),
    )
}

/// `passkey` as an item of the account page's list, with the forms that rename and delete it.
fn passkey_item(passkey: &Credential) -> String {
    let id = webauthn::text(passkey.id.as_bytes());
    let name = escape(passkey.name.as_str());
    let shown = if name.is_empty() {
        "A passkey with no name"
    } else {
        &name
    };
    let registered = OffsetDateTime::from_unix_timestamp(passkey.created_at)
        .map(|at| format!(", registered on {}", at.date()))
        .unwrap_or_default();
    let rename = form(
        "/account/passkeys/rename",
        &[("id", &id)],
        &format!("<label>Name <input name=\"name\" maxlength=\"100\" value=\"{name}\"></label> "),
        "Rename",
    );
    let delete = form("/account/passkeys/delete", &[("id", &id)], "", "Delete");
    format!("<li>{shown}{registered}{rename}{delete}</li>")
}

/// The answer to a refused or failed change of one of the person's passkeys.
async fn passkey_change_refused(
    routes: &LoginRoutes,
    headers: &HeaderMap,
    error: &PasskeyError,
) -> Response {
    let (status, notice) = match error {
        PasskeyError::NotSignedIn => {
            return see_other(&Next::of(Some(ACCOUNT_PATH)).sign_in());
        }
        PasskeyError::NotRecent => {
            return see_other(&Next::of(Some(ACCOUNT_PATH)).sign_in_again());
        }
        PasskeyError::UnknownCredential => (
            StatusCode::NOT_FOUND,
            "<p role=\"alert\">You have no such passkey.</p>",
        ),
        PasskeyError::LastPasskey => (
            StatusCode::CONFLICT,
            "<p role=\"alert\">This is your last passkey and you have no recovery code left, so without it you could not sign in. Get new recovery codes or register another passkey first.</p>",
        ),
        PasskeyError::UnknownCeremony
        | PasskeyError::CredentialTaken
        | PasskeyError::Refused(_)
        | PasskeyError::TooManyRequests { .. }
        | PasskeyError::Entropy
        | PasskeyError::Store(_)
        | PasskeyError::People(_) => return failed(error),
    };
    account_page(routes, headers, status, notice).await
}

/// The refusal of a passkey's name.
const NAME_REFUSED: &str = "a passkey's name is at most 100 characters, with no control character and no space at either end";

/// Gives the passkey the form names the name it carries.
pub(crate) async fn rename_passkey(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(form) = Form::parse(&body) else {
        return bad_form();
    };
    let Ok(name) = form.get("name").unwrap_or_default().parse::<PasskeyName>() else {
        let notice = format!("<p role=\"alert\">{}.</p>", escape(NAME_REFUSED));
        return account_page(&routes, &headers, StatusCode::BAD_REQUEST, &notice).await;
    };
    let token = session(&headers).unwrap_or_default();
    let renamed = match form.get("id").and_then(webauthn::credential_id) {
        Some(id) => {
            let now = (routes.clock)();
            routes.own_passkeys.rename(token, &id, &name, now).await
        }
        None => Err(PasskeyError::UnknownCredential),
    };
    match renamed {
        Ok(()) => see_other(ACCOUNT_PATH),
        Err(error) => passkey_change_refused(&routes, &headers, &error).await,
    }
}

/// Deletes the passkey the form names and ends the sessions signed in with it. Where this session
/// is one, the account page then asks to sign in.
pub(crate) async fn delete_passkey(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(form) = Form::parse(&body) else {
        return bad_form();
    };
    let token = session(&headers).unwrap_or_default();
    let deleted = match form.get("id").and_then(webauthn::credential_id) {
        Some(id) => {
            let now = (routes.clock)();
            routes.own_passkeys.delete(token, &id, now).await
        }
        None => Err(PasskeyError::UnknownCredential),
    };
    match deleted {
        Ok(()) => see_other(ACCOUNT_PATH),
        Err(error) => passkey_change_refused(&routes, &headers, &error).await,
    }
}

/// The list of `codes`, shown once.
pub(crate) fn codes_list(codes: &[RecoveryCode]) -> String {
    let items: String = codes
        .iter()
        .map(|code| format!("<li><code>{}</code></li>", escape(code.as_str())))
        .collect();
    format!(
        "<p>Keep these recovery codes somewhere safe. Each signs you in once where you have no passkey, and they are not shown again.</p><ul>{items}</ul>"
    )
}

/// Replaces the signed-in person's recovery codes and shows the new ones.
pub(crate) async fn replace_recovery_codes(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
) -> Response {
    let token = session(&headers).unwrap_or_default();
    let now = (routes.clock)();
    match routes.people.replace_recovery_codes(token, now).await {
        Ok(codes) => page(
            StatusCode::OK,
            "Your new recovery codes",
            &format!(
                "{}<p><a href=\"{ACCOUNT_PATH}\">Back to your account</a></p>",
                codes_list(&codes)
            ),
        ),
        Err(PeopleError::NotSignedIn) => see_other(&Next::of(Some(ACCOUNT_PATH)).sign_in()),
        Err(PeopleError::NotRecent) => see_other(&Next::of(Some(ACCOUNT_PATH)).sign_in_again()),
        Err(
            error @ (PeopleError::NotAdmin
            | PeopleError::InvalidName(_)
            | PeopleError::UnknownInvitation
            | PeopleError::UnknownPerson
            | PeopleError::UnknownCode
            | PeopleError::TooManyAttempts
            | PeopleError::Entropy
            | PeopleError::Store(_)),
        ) => failed(&error),
    }
}

/// The JSON answer to a registration refused or failed; one of a person who signed in too long ago
/// names where they sign in again, which the script follows.
fn registration_refused(error: &PasskeyError) -> Response {
    if *error == PasskeyError::NotRecent {
        json(
            StatusCode::FORBIDDEN,
            &json!({
                "error": error.to_string(),
                "redirect": Next::of(Some(ACCOUNT_PATH)).sign_in_again(),
            }),
        )
    } else {
        passkey_refused(error)
    }
}

/// Starts registering a passkey for the signed-in person: the options for the browser.
pub(crate) async fn begin_passkey(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
) -> Response {
    let token = session(&headers).unwrap_or_default();
    let now = (routes.clock)();
    match routes.passkeys.begin_registration(token, now).await {
        Ok(options) => json(StatusCode::OK, &webauthn::creation(&options)),
        Err(error) => registration_refused(&error),
    }
}

/// Finishes the registration the browser's session started with the response and name it sent.
pub(crate) async fn finish_passkey(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return refused_json(StatusCode::BAD_REQUEST, "the response is not JSON");
    };
    let (Ok(response), Ok(name)) = (
        webauthn::registration(&body),
        webauthn::text_member(&body, "name"),
    ) else {
        return unreadable();
    };
    let Ok(name) = name.parse::<PasskeyName>() else {
        return refused_json(StatusCode::BAD_REQUEST, NAME_REFUSED);
    };
    let token = session(&headers).unwrap_or_default();
    let now = (routes.clock)();
    match routes
        .passkeys
        .finish_registration(token, &response, &name, now)
        .await
    {
        Ok(_) => json(StatusCode::OK, &json!({ "redirect": ACCOUNT_PATH })),
        Err(error) => registration_refused(&error),
    }
}
