//! A signer for tests whose tokens are readable and distinct, verified by nothing, which keeps the
//! claims of every token it wrote.

use std::sync::{Mutex, PoisonError};

use login::domain::provider::grant::{AccessTokenClaims, IdTokenClaims};
use login::port::driven::provider::token_signing::{SigningError, TokenSigning};

/// Writes an access token as `readable.<sub>.<jti>` and an ID token as `identity.<sub>.<aud>`, and
/// keeps their claims.
#[derive(Debug, Default)]
pub struct RecordingTokenSigning {
    signed: Mutex<Vec<AccessTokenClaims>>,
    id_tokens: Mutex<Vec<IdTokenClaims>>,
}

impl RecordingTokenSigning {
    /// A signer that has written nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The claims of every access token written, the first first.
    #[must_use]
    pub fn signed(&self) -> Vec<AccessTokenClaims> {
        self.signed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The claims of every ID token written, the first first.
    #[must_use]
    pub fn id_tokens(&self) -> Vec<IdTokenClaims> {
        self.id_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait::async_trait]
impl TokenSigning for RecordingTokenSigning {
    async fn sign_access_token(&self, claims: &AccessTokenClaims) -> Result<String, SigningError> {
        self.signed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(claims.clone());
        Ok(format!("readable.{}.{}", claims.subject, claims.token_id))
    }

    async fn sign_id_token(&self, claims: &IdTokenClaims) -> Result<String, SigningError> {
        self.id_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(claims.clone());
        Ok(format!("identity.{}.{}", claims.subject, claims.client_id))
    }
}
