//! A signer for tests whose tokens are readable and distinct, verified by nothing, which keeps the
//! claims of every token it wrote.

use std::sync::{Mutex, PoisonError};

use login::domain::provider::grant::AccessTokenClaims;
use login::port::driven::provider::access_token_signing::{AccessTokenSigning, SigningError};

/// Writes an access token as `readable.<sub>.<jti>` and keeps its claims.
#[derive(Debug, Default)]
pub struct RecordingAccessTokenSigning {
    signed: Mutex<Vec<AccessTokenClaims>>,
}

impl RecordingAccessTokenSigning {
    /// A signer that has written nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The claims of every token written, the first first.
    #[must_use]
    pub fn signed(&self) -> Vec<AccessTokenClaims> {
        self.signed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait::async_trait]
impl AccessTokenSigning for RecordingAccessTokenSigning {
    async fn sign(&self, claims: &AccessTokenClaims) -> Result<String, SigningError> {
        self.signed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(claims.clone());
        Ok(format!("readable.{}.{}", claims.subject, claims.token_id))
    }
}
