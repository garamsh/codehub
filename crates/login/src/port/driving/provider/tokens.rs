//! The token endpoint (RFC 6749, section 3.2): an authorization code, a device code or a refresh
//! token exchanged for an access token.

use std::fmt;

use crate::domain::provider::scope::Scope;
use crate::domain::provider::secret::{REDACTED, Secret};
use crate::port::driven::provider::directory::DirectoryError;
use crate::port::driven::provider::grant_store::GrantStoreError;
use crate::port::driven::provider::token_signing::SigningError;

/// What a client asks of the token endpoint.
#[async_trait::async_trait]
pub trait Tokens: Send + Sync {
    /// The tokens `request` is exchanged for at `now`.
    ///
    /// # Errors
    ///
    /// [`TokenError`]: a refusal the client is answered with its error code, or a failure of the
    /// store, the directory, the signing key or the random number generator.
    async fn exchange(
        &self,
        request: TokenRequest<'_>,
        now: i64,
    ) -> Result<TokenAnswer, TokenError>;

    /// Revokes the grant `token` was issued under, with every token issued under it, where `token`
    /// is a refresh token issued to the client `client_id`, whether or not it was rotated since
    /// (RFC 7009). Any other token, an access token or another client's included, revokes nothing
    /// and is answered alike, so that the answer tells nothing of it.
    ///
    /// # Errors
    ///
    /// [`TokenError::InvalidRequest`] where either is missing, [`TokenError::InvalidClient`] where
    /// no client has the id, and [`TokenError::Store`].
    async fn revoke(&self, client_id: Option<&str>, token: Option<&str>) -> Result<(), TokenError>;
}

/// A token request, by its grant type, each parameter as the request carries it, if it does. Its
/// `Debug` prints the code, verifier and tokens as `<redacted>`.
#[derive(Clone, Copy, PartialEq, Eq)]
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

/// The tokens a request is exchanged for (RFC 6749, section 5.1). Its `Debug` prints the tokens
/// as `<redacted>`.
#[derive(Clone, PartialEq, Eq)]
pub struct TokenAnswer {
    /// The access token, a JWT for codehub's audience.
    pub access_token: String,
    /// How many seconds the access token is valid for.
    pub expires_in: u32,
    /// The scope the access token carries.
    pub scope: Scope,
    /// The refresh token, where the scope holds `offline_access`. It is rotated at each use.
    pub refresh_token: Option<Secret>,
    /// The ID token, a JWT for the client, where the scope holds `openid` and a person approved
    /// just now; a refresh answers none (OpenID Connect Core 1.0, section 12.2).
    pub id_token: Option<String>,
}

/// Each impl below destructures without `..`, so a field added later does not compile until it is
/// listed, and listing it is the moment to decide whether it is a secret. Secrets print as
/// `<redacted>`.
impl fmt::Debug for TokenRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AuthorizationCode {
                client_id,
                code,
                redirect_uri,
                code_verifier,
            } => f
                .debug_struct("AuthorizationCode")
                .field("client_id", client_id)
                .field("code", &code.map(|_| REDACTED))
                .field("redirect_uri", redirect_uri)
                .field("code_verifier", &code_verifier.map(|_| REDACTED))
                .finish(),
            Self::DeviceCode {
                client_id,
                device_code,
            } => f
                .debug_struct("DeviceCode")
                .field("client_id", client_id)
                .field("device_code", &device_code.map(|_| REDACTED))
                .finish(),
            Self::RefreshToken {
                client_id,
                refresh_token,
                scope,
            } => f
                .debug_struct("RefreshToken")
                .field("client_id", client_id)
                .field("refresh_token", &refresh_token.map(|_| REDACTED))
                .field("scope", scope)
                .finish(),
        }
    }
}

impl fmt::Debug for TokenAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            access_token: _,
            expires_in,
            scope,
            refresh_token,
            id_token,
        } = self;
        f.debug_struct("TokenAnswer")
            .field("access_token", &REDACTED)
            .field("expires_in", expires_in)
            .field("scope", scope)
            .field("refresh_token", refresh_token)
            .field("id_token", &id_token.as_ref().map(|_| REDACTED))
            .finish()
    }
}

/// Why a token request was not answered with tokens.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum TokenError {
    /// `invalid_request`, with a description: a required parameter is missing.
    InvalidRequest(&'static str),
    /// `invalid_client`: no client has the id.
    InvalidClient,
    /// `invalid_grant`: the code or refresh token is unknown, expired, used, issued to another
    /// client or for another redirect URI, the verifier does not meet the challenge, or the person
    /// it would issue tokens to is suspended.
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
    /// Whether the person is suspended, or their name, could not be read, so nothing is issued.
    Directory(DirectoryError),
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
            Self::Entropy | Self::Signing(_) | Self::Store(_) | Self::Directory(_) => None,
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
            Self::Directory(error) => write!(f, "{error}"),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::provider::secret::SECRET_BYTES;

    #[test]
    fn a_token_request_debugs_its_codes_verifier_and_tokens_as_redacted() {
        let requests = [
            TokenRequest::AuthorizationCode {
                client_id: Some("web"),
                code: Some("code-value"),
                redirect_uri: Some("https://app.example.com/callback"),
                code_verifier: Some("verifier-value"),
            },
            TokenRequest::DeviceCode {
                client_id: Some("ch"),
                device_code: Some("device-code-value"),
            },
            TokenRequest::RefreshToken {
                client_id: Some("ch"),
                refresh_token: Some("refresh-token-value"),
                scope: Some("openid"),
            },
        ];

        let printed: Vec<String> = requests
            .iter()
            .map(|request| format!("{request:?}"))
            .collect();
        for (printed, kept) in printed.iter().zip(["web", "ch", "openid"]) {
            assert!(!printed.contains("-value"), "{printed}");
            assert!(printed.contains("<redacted>"), "{printed}");
            assert!(printed.contains(kept), "{printed}");
        }
        assert_eq!(
            printed
                .first()
                .map(|printed| printed.matches("<redacted>").count()),
            Some(2)
        );
        let absent = TokenRequest::DeviceCode {
            client_id: Some("ch"),
            device_code: None,
        };
        assert!(!format!("{absent:?}").contains("<redacted>"));
    }

    #[test]
    fn a_token_answer_debugs_its_tokens_as_redacted() {
        let refresh_token = Secret::from_random([0xfb; SECRET_BYTES]);
        let answer = TokenAnswer {
            access_token: "header.claims.signature".to_owned(),
            expires_in: 3_600,
            scope: Scope::default(),
            refresh_token: Some(refresh_token.clone()),
            id_token: Some("header.identity.signature".to_owned()),
        };

        let printed = format!("{answer:?}");
        assert!(!printed.contains("header.claims.signature"), "{printed}");
        assert!(!printed.contains(refresh_token.as_str()), "{printed}");
        assert!(!printed.contains("header.identity.signature"), "{printed}");
        assert_eq!(printed.matches("<redacted>").count(), 3, "{printed}");
        assert!(printed.contains("3600"), "{printed}");
    }
}
