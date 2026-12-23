//! The device authorization grant from start to tokens (RFC 8628), through the provider's ports.

#[cfg(test)]
pub mod common;

use std::sync::Arc;

use common::{AUDIENCE, ISSUER, NOW, harness, settings, subject};
use login::domain::provider::device::{Decision, DeviceAuthorization};
use login::domain::provider::grant::{AccessToken, AuthorizationCode, Grant, RefreshToken};
use login::domain::provider::id::GrantId;
use login::domain::provider::secret::SecretHash;
use login::domain::provider::user_code::UserCode;
use login::port::driven::provider::grant_store::{GrantStore, GrantStoreError};
use login::port::driving::provider::device_flow::{
    DeviceDecisionError, DeviceFlow, DeviceStartError,
};
use login::port::driving::provider::tokens::{TokenError, TokenRequest, Tokens};
use login::use_case::provider::Provider;
use login_adapter_memory::{MemoryGrantStore, RecordingAccessTokenSigning};

/// A store in memory where another poll always took an approved authorization first.
#[derive(Default)]
struct TakenElsewhere(MemoryGrantStore);

#[async_trait::async_trait]
impl GrantStore for TakenElsewhere {
    async fn put_device_authorization(
        &self,
        authorization: &DeviceAuthorization,
        now: i64,
    ) -> Result<(), GrantStoreError> {
        self.0.put_device_authorization(authorization, now).await
    }

    async fn decide_device_authorization(
        &self,
        user_code: &UserCode,
        decision: Decision,
        now: i64,
    ) -> Result<bool, GrantStoreError> {
        self.0
            .decide_device_authorization(user_code, decision, now)
            .await
    }

    async fn poll_device_authorization(
        &self,
        device_code: &SecretHash,
        now: i64,
    ) -> Result<Option<DeviceAuthorization>, GrantStoreError> {
        self.0.poll_device_authorization(device_code, now).await
    }

    async fn take_device_authorization(
        &self,
        _device_code: &SecretHash,
    ) -> Result<bool, GrantStoreError> {
        Ok(false)
    }

    async fn put_authorization_code(
        &self,
        code: &AuthorizationCode,
        now: i64,
    ) -> Result<(), GrantStoreError> {
        self.0.put_authorization_code(code, now).await
    }

    async fn take_authorization_code(
        &self,
        code: &SecretHash,
    ) -> Result<Option<AuthorizationCode>, GrantStoreError> {
        self.0.take_authorization_code(code).await
    }

    async fn create_grant(
        &self,
        grant: &Grant,
        refresh: Option<&RefreshToken>,
        access: &AccessToken,
        now: i64,
    ) -> Result<(), GrantStoreError> {
        self.0.create_grant(grant, refresh, access, now).await
    }

    async fn refresh_token(
        &self,
        token: &SecretHash,
    ) -> Result<Option<(RefreshToken, Grant)>, GrantStoreError> {
        self.0.refresh_token(token).await
    }

    async fn rotate_refresh_token(
        &self,
        used: &SecretHash,
        next: &RefreshToken,
        access: &AccessToken,
        now: i64,
    ) -> Result<bool, GrantStoreError> {
        self.0.rotate_refresh_token(used, next, access, now).await
    }

    async fn revoke_grant(&self, grant: &GrantId) -> Result<(), GrantStoreError> {
        self.0.revoke_grant(grant).await
    }

    async fn access_token(
        &self,
        token: &SecretHash,
    ) -> Result<Option<(AccessToken, Grant)>, GrantStoreError> {
        self.0.access_token(token).await
    }
}

/// The token request of `ch` polling with `device_code`.
#[cfg(test)]
fn poll(device_code: &str) -> TokenRequest<'_> {
    TokenRequest::DeviceCode {
        client_id: Some("ch"),
        device_code: Some(device_code),
    }
}

#[tokio::test]
async fn an_approved_device_authorization_issues_a_token_for_the_subject_once() {
    let harness = harness();
    let provider = &harness.provider;
    let started = provider.start("ch", Some("openid"), NOW).await.unwrap();
    assert_eq!(started.verification_uri, format!("{ISSUER}/device"));
    assert_eq!(
        started.verification_uri_complete,
        format!(
            "{ISSUER}/device?user_code={}",
            started.user_code.as_stored()
        )
    );
    assert_eq!((started.expires_in, started.interval), (600, 5));

    let pending = provider
        .exchange(poll(started.device_code.as_str()), NOW)
        .await;
    assert_eq!(pending, Err(TokenError::AuthorizationPending));

    provider
        .decide(
            &started.user_code.to_string(),
            Decision::Approve(subject(1)),
            NOW + 1,
        )
        .await
        .unwrap();
    let answer = provider
        .exchange(poll(started.device_code.as_str()), NOW + 5)
        .await
        .unwrap();
    assert_eq!(answer.expires_in, 3_600);
    assert_eq!(answer.scope.to_string(), "openid");
    assert_eq!(answer.refresh_token, None);

    let signed = harness.signing.signed();
    let [claims] = signed.as_slice() else {
        panic!("one token was signed: {signed:?}");
    };
    assert_eq!(claims.issuer.as_str(), ISSUER);
    assert_eq!(claims.audience.as_str(), AUDIENCE);
    assert_eq!(claims.subject, subject(1));
    assert_eq!(claims.client_id.as_str(), "ch");
    assert_eq!(claims.expires_at - claims.issued_at, 3_600);

    let again = provider
        .exchange(poll(started.device_code.as_str()), NOW + 10)
        .await;
    assert_eq!(again, Err(TokenError::InvalidGrant));
    assert_eq!(harness.signing.signed().len(), 1);
}

#[tokio::test]
async fn a_denied_device_authorization_is_answered_access_denied() {
    let harness = harness();
    let provider = &harness.provider;
    let started = provider.start("ch", None, NOW).await.unwrap();

    provider
        .decide(started.user_code.as_stored().as_str(), Decision::Deny, NOW)
        .await
        .unwrap();

    assert_eq!(
        provider
            .exchange(poll(started.device_code.as_str()), NOW + 5)
            .await,
        Err(TokenError::AccessDenied)
    );
}

#[tokio::test]
async fn a_device_code_past_its_lifetime_is_expired_and_can_no_longer_be_decided() {
    let harness = harness();
    let provider = &harness.provider;
    let started = provider.start("ch", None, NOW).await.unwrap();

    assert_eq!(
        provider
            .exchange(poll(started.device_code.as_str()), NOW + 599)
            .await,
        Err(TokenError::AuthorizationPending)
    );
    assert_eq!(
        provider
            .exchange(poll(started.device_code.as_str()), NOW + 605)
            .await,
        Err(TokenError::ExpiredToken)
    );
    assert_eq!(
        provider
            .decide(
                &started.user_code.to_string(),
                Decision::Approve(subject(1)),
                NOW + 600
            )
            .await,
        Err(DeviceDecisionError::UnknownCode)
    );
}

#[tokio::test]
async fn polling_sooner_than_the_interval_is_answered_slow_down() {
    let harness = harness();
    let provider = &harness.provider;
    let started = provider.start("ch", None, NOW).await.unwrap();
    let code = started.device_code.as_str();

    assert_eq!(
        provider.exchange(poll(code), NOW).await,
        Err(TokenError::AuthorizationPending)
    );
    assert_eq!(
        provider.exchange(poll(code), NOW + 4).await,
        Err(TokenError::SlowDown)
    );
    assert_eq!(
        provider.exchange(poll(code), NOW + 9).await,
        Err(TokenError::AuthorizationPending)
    );
}

#[tokio::test]
async fn a_device_code_polled_by_another_client_or_unknown_is_an_invalid_grant() {
    let harness = harness();
    let provider = &harness.provider;
    let started = provider.start("ch", None, NOW).await.unwrap();
    provider
        .decide(
            &started.user_code.to_string(),
            Decision::Approve(subject(1)),
            NOW,
        )
        .await
        .unwrap();

    let unknown = provider.exchange(poll("no-such-code"), NOW).await;
    assert_eq!(unknown, Err(TokenError::InvalidGrant));
    let by_desktop = provider
        .exchange(
            TokenRequest::DeviceCode {
                client_id: Some("desktop"),
                device_code: Some(started.device_code.as_str()),
            },
            NOW,
        )
        .await;
    assert_eq!(by_desktop, Err(TokenError::InvalidGrant));
    let by_web = provider
        .exchange(
            TokenRequest::DeviceCode {
                client_id: Some("web"),
                device_code: Some(started.device_code.as_str()),
            },
            NOW,
        )
        .await;
    assert_eq!(by_web, Err(TokenError::UnauthorizedClient));

    assert!(
        provider
            .exchange(poll(started.device_code.as_str()), NOW)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn starting_is_refused_for_an_unknown_client_one_without_the_grant_and_an_unknown_scope() {
    let harness = harness();
    let provider = &harness.provider;

    assert!(
        provider
            .start("ch", Some("openid offline_access"), NOW)
            .await
            .is_ok()
    );
    assert_eq!(
        provider.start("nobody", None, NOW).await,
        Err(DeviceStartError::InvalidClient)
    );
    assert_eq!(
        provider.start("web", None, NOW).await,
        Err(DeviceStartError::UnauthorizedClient)
    );
    assert!(matches!(
        provider.start("ch", Some("openid email"), NOW).await,
        Err(DeviceStartError::InvalidScope(_))
    ));
}

#[tokio::test]
async fn a_decision_on_a_code_nobody_started_or_already_decided_is_refused() {
    let harness = harness();
    let provider = &harness.provider;
    let started = provider.start("ch", None, NOW).await.unwrap();
    let user_code = started.user_code.to_string();

    let unknown = if user_code == "BCDF-GHJK" {
        "CDFG-HJKL"
    } else {
        "BCDF-GHJK"
    };
    assert_eq!(
        provider.decide(unknown, Decision::Deny, NOW).await,
        Err(DeviceDecisionError::UnknownCode)
    );
    assert_eq!(
        provider.decide("not a code", Decision::Deny, NOW).await,
        Err(DeviceDecisionError::UnknownCode)
    );

    assert_eq!(
        provider
            .decide(&user_code, Decision::Approve(subject(1)), NOW)
            .await,
        Ok(())
    );
    assert_eq!(
        provider.decide(&user_code, Decision::Deny, NOW).await,
        Err(DeviceDecisionError::UnknownCode)
    );
}

#[tokio::test]
async fn an_approval_another_poll_took_first_issues_nothing() {
    let signing = Arc::new(RecordingAccessTokenSigning::new());
    let provider = Provider::new(
        Arc::new(TakenElsewhere::default()),
        signing.clone(),
        settings(),
    );
    let started = provider.start("ch", None, NOW).await.unwrap();
    provider
        .decide(
            &started.user_code.to_string(),
            Decision::Approve(subject(1)),
            NOW,
        )
        .await
        .unwrap();

    assert_eq!(
        provider
            .exchange(poll(started.device_code.as_str()), NOW)
            .await,
        Err(TokenError::InvalidGrant)
    );
    assert!(signing.signed().is_empty());
}
