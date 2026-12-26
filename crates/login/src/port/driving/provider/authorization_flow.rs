//! The authorization code grant (RFC 6749, section 4.1) with PKCE (RFC 7636): a request is
//! checked, then approved by a person signed in as a subject.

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

    /// Approves a checked request for `subject`, the subject the person signed in as, at `now`,
    /// and returns the code to send to its redirect URI.
    ///
    /// # Errors
    ///
    /// [`ApprovalError`] where no code could be drawn or kept.
    async fn approve(
        &self,
        authorization: CheckedAuthorization,
        subject: Subject,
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

/// The refusals an authorization request is answered at its redirect URI with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RedirectError {
    /// `invalid_request`, with a description: a parameter is missing or not taken, a code
    /// challenge without `S256` included (RFC 7636, section 4.4.1).
    InvalidRequest(&'static str),
    /// `unsupported_response_type`: the response type is not `code`.
    UnsupportedResponseType,
    /// `invalid_scope`: the scope is not one the provider grants.
    InvalidScope,
}

impl RedirectError {
    /// The error code the redirect carries.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "invalid_request",
            Self::UnsupportedResponseType => "unsupported_response_type",
            Self::InvalidScope => "invalid_scope",
        }
    }

    /// The description the redirect carries, where there is one.
    #[must_use]
    pub const fn description(self) -> Option<&'static str> {
        match self {
            Self::InvalidRequest(description) => Some(description),
            Self::UnsupportedResponseType | Self::InvalidScope => None,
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
}
