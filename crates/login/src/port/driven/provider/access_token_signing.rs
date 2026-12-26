//! Signing an access token with the login module's own key, whose public half the JWKS publishes.

use std::fmt;

use crate::domain::provider::grant::AccessTokenClaims;

/// Turns an access token's claims into the token a client presents.
#[async_trait::async_trait]
pub trait AccessTokenSigning: Send + Sync {
    /// The signed token of `claims`, which a verifier reading the published keys accepts.
    ///
    /// # Errors
    ///
    /// [`SigningError::Unavailable`] where the key cannot be reached or nothing could be signed.
    async fn sign(&self, claims: &AccessTokenClaims) -> Result<String, SigningError>;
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
