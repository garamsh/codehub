use std::sync::Mutex;

use app::port::driven::checks::identity_token_issuance::{
    IdentityClaims, IdentityTokenIssuance, IdentityTokenIssuanceError,
};

use crate::lock;

/// Identity token issuance that signs nothing: its token is `memory-identity-token-<n>`, and the
/// harness reads the claims each carries back with
/// [`MemoryIdentityTokenIssuance::carried_by`].
#[derive(Default)]
pub struct MemoryIdentityTokenIssuance {
    issued: Mutex<Vec<IdentityClaims>>,
}

impl MemoryIdentityTokenIssuance {
    /// The claims the token `token` carries; `None` where this adapter issued no such token.
    #[must_use]
    pub fn carried_by(&self, token: &str) -> Option<IdentityClaims> {
        let number: usize = token.strip_prefix("memory-identity-token-")?.parse().ok()?;
        lock(&self.issued).get(number).cloned()
    }
}

#[async_trait::async_trait]
impl IdentityTokenIssuance for MemoryIdentityTokenIssuance {
    async fn issue(&self, claims: &IdentityClaims) -> Result<String, IdentityTokenIssuanceError> {
        let mut issued = lock(&self.issued);
        issued.push(claims.clone());
        Ok(format!("memory-identity-token-{}", issued.len() - 1))
    }
}
