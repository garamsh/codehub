//! The token endpoint (RFC 6749, section 3.2): an authorization code, a device code or a refresh
//! token exchanged for an access token.

use std::fmt;

use crate::domain::provider::scope::Scope;
use crate::domain::provider::secret::Secret;
use crate::port::driven::provider::access_token_signing::SigningError;
use crate::port::driven::provider::grant_store::GrantStoreError;

/// What a client asks of the token endpoint.
#[async_trait::async_trait]
pub trait Tokens: Send + Sync {
    /// The tokens `request` is exchanged for at `now`.
    ///
    /// # Errors
    ///
    /// [`TokenError`]: a refusal the client is answered with its error code, or a failure of the
    /// store, the signing key or the random number generator.
    async fn exchange(
        &self,
        request: TokenRequest<'_>,
        now: i64,
    ) -> Result<TokenAnswer, TokenError>;
}

/// A token request, by its grant type, each parameter as the request carries it, if it does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TokenRequest<'a> {
    /// `authorization_code` (RFC 6749, section 4.1.3; RFC 7636, section 4.5).
    AuthorizationCode {
        /// `client_id`.
        client_id: Option<&'a str>,
        /// `code`.
        code: Option<&'a str>,
        /// `redirect_uri`.
        redirect_uri: Option<&'a str>,
        /// `code_verifier`.
        code_verifier: Option<&'a str>,
    },
    /// `urn:ietf:params:oauth:grant-type:device_code` (RFC 8628, section 3.4).
    DeviceCode {
        /// `client_id`.
        client_id: Option<&'a str>,
        /// `device_code`.
        device_code: Option<&'a str>,
    },
    /// `refresh_token` (RFC 6749, section 6).
    RefreshToken {
        /// `client_id`.
        client_id: Option<&'a str>,
        /// `refresh_token`.
        refresh_token: Option<&'a str>,
        /// `scope`, which narrows the grant's where given.
        scope: Option<&'a str>,
    },
}

/// The tokens a request is exchanged for (RFC 6749, section 5.1).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TokenAnswer {
    /// The access token, a JWT for codehub's audience.
    pub access_token: String,
    /// How many seconds the access token is valid for.
    pub expires_in: u32,
    /// The scope the access token carries.
    pub scope: Scope,
    /// The refresh token, where the scope holds `offline_access`. It is rotated at each use.
    pub refresh_token: Option<Secret>,
}

/// Why a token request was not answered with tokens.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum TokenError {
    /// `invalid_request`, with a description: a required parameter is missing.
    InvalidRequest(&'static str),
    /// `invalid_client`: no client has the id.
    InvalidClient,
    /// `invalid_grant`: the code or refresh token is unknown, expired, used, issued to another
    /// client or for another redirect URI, or the verifier does not meet the challenge.
    InvalidGrant,
    /// `unauthorized_client`: the client may not use this grant type.
    UnauthorizedClient,
    /// `invalid_scope`: the scope is not one the provider grants, or exceeds the grant's.
    InvalidScope,
    /// `authorization_pending`: nobody has decided the device authorization yet.
    AuthorizationPending,
    /// `slow_down`: the client polls too often.
    SlowDown,
    /// `access_denied`: the person refused the device authorization.
    AccessDenied,
    /// `expired_token`: the device code expired.
    ExpiredToken,
    /// The system's random number generator failed.
    Entropy,
    /// The signing key failed.
    Signing(SigningError),
    /// The store failed.
    Store(GrantStoreError),
}

impl TokenError {
    /// The error code the client is answered with (RFC 6749, section 5.2; RFC 8628, section 3.5),
    /// or `None` where the provider failed rather than refused.
    #[must_use]
    pub const fn code(&self) -> Option<&'static str> {
        match self {
            Self::InvalidRequest(_) => Some("invalid_request"),
            Self::InvalidClient => Some("invalid_client"),
            Self::InvalidGrant => Some("invalid_grant"),
            Self::UnauthorizedClient => Some("unauthorized_client"),
            Self::InvalidScope => Some("invalid_scope"),
            Self::AuthorizationPending => Some("authorization_pending"),
            Self::SlowDown => Some("slow_down"),
            Self::AccessDenied => Some("access_denied"),
            Self::ExpiredToken => Some("expired_token"),
            Self::Entropy | Self::Signing(_) | Self::Store(_) => None,
        }
    }
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(description) => write!(f, "invalid_request: {description}"),
            Self::Entropy => f.write_str("no random bytes for the tokens"),
            Self::Signing(error) => write!(f, "{error}"),
            Self::Store(error) => write!(f, "{error}"),
            Self::InvalidClient
            | Self::InvalidGrant
            | Self::UnauthorizedClient
            | Self::InvalidScope
            | Self::AuthorizationPending
            | Self::SlowDown
            | Self::AccessDenied
            | Self::ExpiredToken => f.write_str(self.code().unwrap_or("server_error")),
        }
    }
}

impl std::error::Error for TokenError {}
