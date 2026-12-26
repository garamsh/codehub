//! Signing the provider's tokens with the login module's own key, whose public half the JWKS
//! publishes.

use std::fmt;

use crate::domain::provider::grant::{AccessTokenClaims, IdTokenClaims};

/// Turns a token's claims into the token a client is answered with.
#[async_trait::async_trait]
pub trait TokenSigning: Send + Sync {
    /// The signed access token of `claims`, which a verifier reading the published keys accepts.
    ///
    /// # Errors
    ///
    /// [`SigningError::Unavailable`] where the key cannot be reached or nothing could be signed.
    async fn sign_access_token(&self, claims: &AccessTokenClaims) -> Result<String, SigningError>;

    /// The signed ID token of `claims`, which no resource server takes for an access token.
    ///
    /// # Errors
    ///
    /// [`SigningError::Unavailable`] where the key cannot be reached or nothing could be signed.
    async fn sign_id_token(&self, claims: &IdTokenClaims) -> Result<String, SigningError>;
}

/// Why no token was signed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SigningError {
    /// The key cannot be reached or did not sign; carries a description that names no secret.
    Unavailable(String),
}

impl fmt::Display for SigningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(description) => write!(f, "signing failed: {description}"),
        }
    }
}

impl std::error::Error for SigningError {}
