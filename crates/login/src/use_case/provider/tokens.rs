//! The token endpoint: redeeming an authorization code, polling with a device code and rotating a
//! refresh token, each answered with an access token for codehub's audience.

use crate::domain::provider::client::{Client, ClientId};
use crate::domain::provider::device::PollOutcome;
use crate::domain::provider::grant::{AccessToken, AccessTokenClaims, Grant, RefreshToken};
use crate::domain::provider::id::{GrantId, Subject};
use crate::domain::provider::scope::{Scope, ScopeValue};
use crate::domain::provider::secret::{Secret, SecretHash, token_id};
use crate::port::driven::provider::grant_store::CodeRedemption;
use crate::port::driving::provider::tokens::{TokenAnswer, TokenError, TokenRequest, Tokens};
use crate::use_case::provider::{Provider, random, unix_millis};

#[async_trait::async_trait]
impl Tokens for Provider {
    async fn exchange(
        &self,
        request: TokenRequest<'_>,
        now: i64,
    ) -> Result<TokenAnswer, TokenError> {
        match request {
            TokenRequest::AuthorizationCode {
                client_id,
                code,
                redirect_uri,
                code_verifier,
            } => {
                let client = self.client(client_id)?;
                if !client.takes_authorization_code() {
                    return Err(TokenError::UnauthorizedClient);
                }
                let code = code.ok_or(TokenError::InvalidRequest("code is required"))?;
                let redirect_uri =
                    redirect_uri.ok_or(TokenError::InvalidRequest("redirect_uri is required"))?;
                let verifier =
                    code_verifier.ok_or(TokenError::InvalidRequest("code_verifier is required"))?;
                self.redeem_code(client, code, redirect_uri, verifier, now)
                    .await
            }
            TokenRequest::DeviceCode {
                client_id,
                device_code,
            } => {
                let client = self.client(client_id)?;
                if !client.takes_device_grant() {
                    return Err(TokenError::UnauthorizedClient);
                }
                let device_code =
                    device_code.ok_or(TokenError::InvalidRequest("device_code is required"))?;
                self.poll_device(client, device_code, now).await
            }
            TokenRequest::RefreshToken {
                client_id,
                refresh_token,
                scope,
            } => {
                let client = self.client(client_id)?;
                let refresh_token =
                    refresh_token.ok_or(TokenError::InvalidRequest("refresh_token is required"))?;
                self.refresh(client, refresh_token, scope, now).await
            }
        }
    }
}

impl Provider {
    /// The client a token request names.
    fn client(&self, client_id: Option<&str>) -> Result<&Client, TokenError> {
        let client_id = client_id.ok_or(TokenError::InvalidRequest("client_id is required"))?;
        self.settings
            .clients
            .get(client_id)
            .ok_or(TokenError::InvalidClient)
    }

    /// Redeems `code` once: it must have been issued to `client` for `redirect_uri`, be unexpired
    /// and have a challenge `verifier` meets (RFC 6749, section 4.1.3; RFC 7636, section 4.6). A
    /// code redeemed before revokes the grant created for it, since one of its holders copied it
    /// (RFC 6749, section 4.1.2).
    async fn redeem_code(
        &self,
        client: &Client,
        code: &str,
        redirect_uri: &str,
        verifier: &str,
        now: i64,
    ) -> Result<TokenAnswer, TokenError> {
        let code = SecretHash::of(code);
        let redemption = self
            .store
            .redeem_authorization_code(&code)
            .await
            .map_err(TokenError::Store)?;
        let kept = match redemption {
            CodeRedemption::Redeemed(kept) => kept,
            CodeRedemption::Unknown | CodeRedemption::PresentedAgain => {
                return Err(TokenError::InvalidGrant);
            }
        };
        let redeemable = kept.client_id == *client.id()
            && now < kept.expires_at
            && kept.redirect_uri.as_str() == redirect_uri
            && kept.challenge.is_met_by(verifier);
        if !redeemable {
            return Err(TokenError::InvalidGrant);
        }
        self.issue(kept.subject, client.id(), kept.scope, Some(&code), now)
            .await
    }

    /// Answers a poll with `device_code` (RFC 8628, section 3.5), issuing the tokens once the
    /// person approved.
    async fn poll_device(
        &self,
        client: &Client,
        device_code: &str,
        now: i64,
    ) -> Result<TokenAnswer, TokenError> {
        let device_code = SecretHash::of(device_code);
        let Some(authorization) = self
            .store
            .poll_device_authorization(&device_code, now)
            .await
            .map_err(TokenError::Store)?
        else {
            return Err(TokenError::InvalidGrant);
        };
        if authorization.client_id != *client.id() {
            return Err(TokenError::InvalidGrant);
        }
        match authorization.poll(now) {
            PollOutcome::Pending => Err(TokenError::AuthorizationPending),
            PollOutcome::SlowDown => Err(TokenError::SlowDown),
            PollOutcome::Expired => Err(TokenError::ExpiredToken),
            PollOutcome::Denied => Err(TokenError::AccessDenied),
            PollOutcome::Approved(subject) => {
                // A concurrent poll that took it first issued the tokens.
                let taken = self
                    .store
                    .take_device_authorization(&device_code)
                    .await
                    .map_err(TokenError::Store)?;
                if !taken {
                    return Err(TokenError::InvalidGrant);
                }
                self.issue(subject, client.id(), authorization.scope, None, now)
                    .await
            }
        }
    }

    /// Rotates the refresh token `presented`: it is marked used and a new one issued with a new
    /// access token, unless the person its grant names is suspended. A used token presented again
    /// revokes its grant, since one of its holders copied it (RFC 9700, section 4.14.2).
    async fn refresh(
        &self,
        client: &Client,
        presented: &str,
        scope: Option<&str>,
        now: i64,
    ) -> Result<TokenAnswer, TokenError> {
        let presented = SecretHash::of(presented);
        let Some((token, grant)) = self
            .store
            .refresh_token(&presented)
            .await
            .map_err(TokenError::Store)?
        else {
            return Err(TokenError::InvalidGrant);
        };
        if grant.client_id != *client.id() {
            return Err(TokenError::InvalidGrant);
        }
        if token.used {
            self.store
                .revoke_grant(&grant.id)
                .await
                .map_err(TokenError::Store)?;
            return Err(TokenError::InvalidGrant);
        }
        if grant.revoked || now >= token.expires_at {
            return Err(TokenError::InvalidGrant);
        }
        self.refuse_suspended(&grant.subject).await?;
        let scope = match scope {
            None => grant.scope.clone(),
            Some(asked) => {
                let asked: Scope = asked.parse().map_err(|_| TokenError::InvalidScope)?;
                if !asked.is_within(&grant.scope) {
                    return Err(TokenError::InvalidScope);
                }
                asked
            }
        };
        let next = Secret::from_random(random().ok_or(TokenError::Entropy)?);
        let next_record = RefreshToken {
            token: next.hash(),
            grant_id: grant.id,
            expires_at: now + i64::from(self.settings.lifetimes.refresh_token),
            used: false,
        };
        let (access_token, access) = self.sign(&grant, scope.clone(), now).await?;
        let rotated = self
            .store
            .rotate_refresh_token(&presented, &next_record, &access, now)
            .await
            .map_err(TokenError::Store)?;
        if !rotated {
            // Another request used the token since it was read: that is a reuse too.
            self.store
                .revoke_grant(&grant.id)
                .await
                .map_err(TokenError::Store)?;
            return Err(TokenError::InvalidGrant);
        }
        Ok(TokenAnswer {
            access_token,
            expires_in: self.settings.lifetimes.access_token,
            scope,
            refresh_token: Some(next),
        })
    }

    /// Refuses the person named `subject` where they are suspended, with
    /// [`TokenError::InvalidGrant`], and where that cannot be read, with
    /// [`TokenError::Suspensions`]: nothing is issued to them either way.
    async fn refuse_suspended(&self, subject: &Subject) -> Result<(), TokenError> {
        if self
            .suspensions
            .suspended(subject)
            .await
            .map_err(TokenError::Suspensions)?
        {
            Err(TokenError::InvalidGrant)
        } else {
            Ok(())
        }
    }

    /// Creates a grant for `subject` and `client_id` with `scope`, and issues its first access
    /// token and, where the scope holds `offline_access`, its first refresh token; nothing is
    /// issued to a suspended person. Where the grant is created for the authorization code that
    /// hashes to `code`, nothing is issued once that code was presented again.
    async fn issue(
        &self,
        subject: Subject,
        client_id: &ClientId,
        scope: Scope,
        code: Option<&SecretHash>,
        now: i64,
    ) -> Result<TokenAnswer, TokenError> {
        self.refuse_suspended(&subject).await?;
        let lifetimes = self.settings.lifetimes;
        let id = GrantId::new_v7(unix_millis(now), random().ok_or(TokenError::Entropy)?);
        let refresh = if scope.contains(ScopeValue::OfflineAccess) {
            Some(Secret::from_random(random().ok_or(TokenError::Entropy)?))
        } else {
            None
        };
        let access_expiry = now + i64::from(lifetimes.access_token);
        let refresh_expiry = now + i64::from(lifetimes.refresh_token);
        let grant = Grant {
            id,
            subject,
            client_id: client_id.clone(),
            scope: scope.clone(),
            expires_at: if refresh.is_some() {
                access_expiry.max(refresh_expiry)
            } else {
                access_expiry
            },
            revoked: false,
        };
        let (access_token, access) = self.sign(&grant, scope.clone(), now).await?;
        let refresh_record = refresh.as_ref().map(|secret| RefreshToken {
            token: secret.hash(),
            grant_id: id,
            expires_at: refresh_expiry,
            used: false,
        });
        let created = self
            .store
            .create_grant(&grant, refresh_record.as_ref(), &access, code, now)
            .await
            .map_err(TokenError::Store)?;
        if !created {
            return Err(TokenError::InvalidGrant);
        }
        Ok(TokenAnswer {
            access_token,
            expires_in: lifetimes.access_token,
            scope,
            refresh_token: refresh,
        })
    }

    /// Signs an access token under `grant` carrying `scope`, and the record the store keeps of it.
    async fn sign(
        &self,
        grant: &Grant,
        scope: Scope,
        now: i64,
    ) -> Result<(String, AccessToken), TokenError> {
        let token_id = token_id(random().ok_or(TokenError::Entropy)?);
        let expires_at = now + i64::from(self.settings.lifetimes.access_token);
        let claims = AccessTokenClaims {
            issuer: self.settings.issuer.clone(),
            subject: grant.subject,
            audience: self.settings.audience.clone(),
            client_id: grant.client_id.clone(),
            scope: scope.clone(),
            issued_at: now,
            expires_at,
            token_id: token_id.clone(),
        };
        let signed = self
            .signing
            .sign(&claims)
            .await
            .map_err(TokenError::Signing)?;
        let record = AccessToken {
            token: SecretHash::of(&signed),
            grant_id: grant.id,
            token_id,
            scope,
            issued_at: now,
            expires_at,
        };
        Ok((signed, record))
    }
}
