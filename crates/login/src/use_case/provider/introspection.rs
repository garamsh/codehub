//! Introspection: an access token is active while it has not expired, its grant stands and the
//! person it names is not suspended.

use crate::domain::provider::grant::AccessTokenClaims;
use crate::domain::provider::secret::SecretHash;
use crate::port::driving::provider::introspection::{
    Introspected, Introspection, IntrospectionError,
};
use crate::use_case::provider::Provider;

#[async_trait::async_trait]
impl Introspection for Provider {
    async fn introspect(
        &self,
        client_id: &str,
        client_secret: &str,
        token: &str,
        now: i64,
    ) -> Result<Introspected, IntrospectionError> {
        if !self
            .settings
            .introspection
            .authenticates(client_id, client_secret)
        {
            return Err(IntrospectionError::Unauthenticated);
        }
        let Some((access, grant)) = self
            .store
            .access_token(&SecretHash::of(token))
            .await
            .map_err(IntrospectionError::Store)?
        else {
            return Ok(Introspected::Inactive);
        };
        if grant.revoked || now >= access.expires_at {
            return Ok(Introspected::Inactive);
        }
        if self
            .suspensions
            .suspended(&grant.subject)
            .await
            .map_err(IntrospectionError::Suspensions)?
        {
            return Ok(Introspected::Inactive);
        }
        Ok(Introspected::Active(AccessTokenClaims {
            issuer: self.settings.issuer.clone(),
            subject: grant.subject,
            audience: self.settings.audience.clone(),
            client_id: grant.client_id,
            scope: access.scope,
            issued_at: access.issued_at,
            expires_at: access.expires_at,
            token_id: access.token_id,
        }))
    }
}
