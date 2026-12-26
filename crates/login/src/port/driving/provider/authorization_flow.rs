//! The authorization code grant (RFC 6749, section 4.1) with PKCE (RFC 7636): a request is
//! checked, then approved by a person signed in as a subject. The parameters OpenID Connect adds
//! are taken with it (OpenID Connect Core 1.0, section 3.1.2.1).

use std::fmt;

use crate::domain::provider::client::{ClientId, RedirectUri};
use crate::domain::provider::code_challenge::CodeChallenge;
use crate::domain::provider::id::Subject;
use crate::domain::provider::scope::Scope;
use crate::domain::provider::secret::Secret;
use crate::port::driven::provider::grant_store::GrantStoreError;

/// What the outside asks of an authorization request.
#[async_trait::async_trait]
pub trait AuthorizationFlow: Send + Sync {
    /// Checks an authorization request before a person is asked to approve it.
    ///
    /// # Errors
    ///
    /// [`AuthorizationError::UnknownClient`] and [`AuthorizationError::InvalidRedirectUri`],
    /// which are told to the person and never sent to the redirect URI, and
    /// [`AuthorizationError::Redirect`] for every other refusal, which is.
    fn check(
        &self,
        request: &AuthorizationRequest<'_>,
    ) -> Result<CheckedAuthorization, AuthorizationError>;

    /// Approves a checked request for `subject`, the subject the person signed in as at
    /// `authenticated_at` where that is known, at `now`, and returns the code to send to its
    /// redirect URI.
    ///
    /// # Errors
    ///
    /// [`ApprovalError`] where no code could be drawn or kept.
    async fn approve(
        &self,
        authorization: CheckedAuthorization,
        subject: Subject,
        authenticated_at: Option<i64>,
        now: i64,
    ) -> Result<Approved, ApprovalError>;
}

/// An authorization request's parameters, each as the request carries it, if it does.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct AuthorizationRequest<'a> {
    /// `response_type`.
    pub response_type: Option<&'a str>,
    /// `client_id`.
    pub client_id: Option<&'a str>,
    /// `redirect_uri`.
    pub redirect_uri: Option<&'a str>,
    /// `scope`.
    pub scope: Option<&'a str>,
    /// `state`.
    pub state: Option<&'a str>,
    /// `code_challenge`.
    pub code_challenge: Option<&'a str>,
    /// `code_challenge_method`.
    pub code_challenge_method: Option<&'a str>,
    /// `response_mode`.
    pub response_mode: Option<&'a str>,
    /// `nonce`.
    pub nonce: Option<&'a str>,
    /// `prompt`.
    pub prompt: Option<&'a str>,
    /// `max_age`.
    pub max_age: Option<&'a str>,
    /// `request`, a request object, which is not taken.
    pub request: Option<&'a str>,
    /// `request_uri`, where a request object is, which is not taken.
    pub request_uri: Option<&'a str>,
}

/// A request found valid, waiting for a person's approval.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CheckedAuthorization {
    /// The client asking.
    pub client_id: ClientId,
    /// The registered redirect URI the request names.
    pub redirect_uri: RedirectUri,
    /// The scope asked for.
    pub scope: Scope,
    /// The challenge the token request's verifier must meet.
    pub challenge: CodeChallenge,
    /// The client's `state`, sent back with the answer.
    pub state: Option<String>,
    /// The `nonce` the ID token repeats.
    pub nonce: Option<String>,
    /// What the client asks of the person besides their approval.
    pub prompt: Prompt,
    /// How many seconds ago the person may have signed in, at most, where the client says.
    pub max_age: Option<u32>,
}

/// What a request's `prompt` asks (OpenID Connect Core 1.0, section 3.1.2.1). Approval is asked for
/// every request, so `consent` asks nothing more.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Prompt {
    /// Whatever the request needs: signing in where nobody is, and the approval.
    AsNeeded,
    /// `none`: no page may be shown.
    Nothing,
    /// `login`, or `select_account`: the person signs in again though they are signed in.
    SignIn,
}

impl Prompt {
    /// The prompt `text` asks for, or the description of why it is refused.
    ///
    /// # Errors
    ///
    /// Where a value is not one OpenID Connect names, or `none` is not alone.
    pub fn from_request(text: Option<&str>) -> Result<Self, &'static str> {
        let Some(text) = text else {
            return Ok(Self::AsNeeded);
        };
        let mut prompt = Self::AsNeeded;
        for value in text.split(' ') {
            match value {
                "none" if text == "none" => prompt = Self::Nothing,
                "none" => return Err("prompt none is asked alone"),
                "login" | "select_account" => prompt = Self::SignIn,
                "consent" => {}
                _ => return Err("prompt holds a value that is not known"),
            }
        }
        Ok(prompt)
    }
}

impl CheckedAuthorization {
    /// Whether a person who signed in at `authenticated_at`, `None` where that is not known, may
    /// answer the request at `now` without signing in again. Where they were sent to sign in for
    /// this request at `sent_at`, only a sign-in since then will do, and it does whatever the
    /// `prompt` and `max_age` that sent them, so that they are sent once.
    #[must_use]
    pub fn takes_sign_in_at(
        &self,
        authenticated_at: Option<i64>,
        sent_at: Option<i64>,
        now: i64,
    ) -> bool {
        if let Some(sent_at) = sent_at {
            return authenticated_at.is_some_and(|at| at >= sent_at);
        }
        let is_recent = self.max_age.is_none_or(|max_age| {
            authenticated_at.is_some_and(|at| now.saturating_sub(at) <= i64::from(max_age))
        });
        self.prompt != Prompt::SignIn && is_recent
    }
}

/// An approved request: the code and where to send it. Its `Debug` prints the code as
/// `<redacted>`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Approved {
    /// The redirect URI to send the code to.
    pub redirect_uri: RedirectUri,
    /// The authorization code.
    pub code: Secret,
    /// The client's `state`, sent back with the code.
    pub state: Option<String>,
}

/// Why an authorization request was refused.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum AuthorizationError {
    /// The request names no client the provider serves. Told to the person only, since there is
    /// no redirect URI known to be the client's (RFC 6749, section 4.1.2.1).
    UnknownClient,
    /// The request names no redirect URI, or one the client did not register. Told to the person
    /// only, for the same reason.
    InvalidRedirectUri,
    /// Any other refusal, sent to the redirect URI.
    Redirect(RedirectedError),
}

impl fmt::Display for AuthorizationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownClient => f.write_str("the request names no client served here"),
            Self::InvalidRedirectUri => {
                f.write_str("the request names no redirect URI the client registered")
            }
            Self::Redirect(redirected) => write!(f, "{}", redirected.error.code()),
        }
    }
}

impl std::error::Error for AuthorizationError {}

/// A refusal sent to the client's redirect URI (RFC 6749, section 4.1.2.1).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RedirectedError {
    /// The registered redirect URI to send it to.
    pub redirect_uri: RedirectUri,
    /// The client's `state`, sent back with it.
    pub state: Option<String>,
    /// The refusal.
    pub error: RedirectError,
}

/// The refusals an authorization request is answered at its redirect URI with (RFC 6749, section
/// 4.1.2.1; OpenID Connect Core 1.0, section 3.1.2.6).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RedirectError {
    /// `invalid_request`, with a description: a parameter is missing or not taken, a code
    /// challenge without `S256` included (RFC 7636, section 4.4.1).
    InvalidRequest(&'static str),
    /// `unsupported_response_type`: the response type is not `code`.
    UnsupportedResponseType,
    /// `invalid_scope`: the scope is not one the provider grants.
    InvalidScope,
    /// `access_denied`: the person refused the request.
    AccessDenied,
    /// `login_required`: the person must sign in, and the request lets no page be shown.
    LoginRequired,
    /// `consent_required`: the person must approve, and the request lets no page be shown.
    ConsentRequired,
    /// `request_not_supported`: the request carries a request object.
    RequestNotSupported,
    /// `request_uri_not_supported`: the request names where a request object is.
    RequestUriNotSupported,
}

impl RedirectError {
    /// The error code the redirect carries.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "invalid_request",
            Self::UnsupportedResponseType => "unsupported_response_type",
            Self::InvalidScope => "invalid_scope",
            Self::AccessDenied => "access_denied",
            Self::LoginRequired => "login_required",
            Self::ConsentRequired => "consent_required",
            Self::RequestNotSupported => "request_not_supported",
            Self::RequestUriNotSupported => "request_uri_not_supported",
        }
    }

    /// The description the redirect carries, where there is one.
    #[must_use]
    pub const fn description(self) -> Option<&'static str> {
        match self {
            Self::InvalidRequest(description) => Some(description),
            Self::UnsupportedResponseType
            | Self::InvalidScope
            | Self::AccessDenied
            | Self::LoginRequired
            | Self::ConsentRequired
            | Self::RequestNotSupported
            | Self::RequestUriNotSupported => None,
        }
    }
}

/// Why an approved request got no code.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ApprovalError {
    /// The system's random number generator failed.
    Entropy,
    /// The store failed.
    Store(GrantStoreError),
}

impl fmt::Display for ApprovalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Entropy => f.write_str("no random bytes for the code"),
            Self::Store(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ApprovalError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::provider::secret::SECRET_BYTES;

    #[test]
    fn an_approval_debugs_its_code_as_redacted() {
        let code = Secret::from_random([0xfb; SECRET_BYTES]);
        let approved = Approved {
            redirect_uri: "https://app.example.com/callback".parse().unwrap(),
            code: code.clone(),
            state: Some("xyz".to_owned()),
        };

        let printed = format!("{approved:?}");
        assert!(!printed.contains(code.as_str()), "{printed}");
        assert!(printed.contains("<redacted>"), "{printed}");
        assert!(printed.contains("xyz"), "{printed}");
    }

    #[test]
    fn a_prompt_is_read_by_its_values_and_none_stands_alone() {
        for (text, prompt) in [
            (None, Prompt::AsNeeded),
            (Some("consent"), Prompt::AsNeeded),
            (Some("none"), Prompt::Nothing),
            (Some("login"), Prompt::SignIn),
            (Some("select_account consent"), Prompt::SignIn),
        ] {
            assert_eq!(Prompt::from_request(text), Ok(prompt), "{text:?}");
        }
        for refused in ["none login", "login none", "create", "login  consent"] {
            assert!(Prompt::from_request(Some(refused)).is_err(), "{refused}");
        }
    }

    #[test]
    fn a_sign_in_answers_a_request_while_it_is_as_recent_as_asked() {
        let checked = |prompt, max_age| CheckedAuthorization {
            client_id: "web".parse().unwrap(),
            redirect_uri: "https://app.example.com/callback".parse().unwrap(),
            scope: Scope::default(),
            challenge: CodeChallenge::from_stored("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM")
                .unwrap(),
            state: None,
            nonce: None,
            prompt,
            max_age,
        };
        let any = checked(Prompt::AsNeeded, None);
        assert!(any.takes_sign_in_at(Some(1), None, 1_000));
        assert!(any.takes_sign_in_at(None, None, 1_000));

        let recent = checked(Prompt::AsNeeded, Some(60));
        assert!(recent.takes_sign_in_at(Some(940), None, 1_000));
        assert!(!recent.takes_sign_in_at(Some(939), None, 1_000));
        assert!(!recent.takes_sign_in_at(None, None, 1_000));

        let again = checked(Prompt::SignIn, None);
        assert!(!again.takes_sign_in_at(Some(1_000), None, 1_000));
        // Sent to sign in at 990, a sign-in since then answers and one before it does not.
        assert!(again.takes_sign_in_at(Some(990), Some(990), 1_000));
        assert!(!again.takes_sign_in_at(Some(989), Some(990), 1_000));
        assert!(!again.takes_sign_in_at(None, Some(990), 1_000));
    }
}
