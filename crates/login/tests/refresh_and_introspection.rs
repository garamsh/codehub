//! Refresh token rotation (RFC 9700, section 4.14.2) and introspection (RFC 7662), through the
//! provider's ports: a reused refresh token revokes its grant, which introspection reflects at
//! once.

#[cfg(test)]
pub mod common;

use std::sync::Arc;

use common::{
    AUDIENCE, INTROSPECTION, ISSUER, NOW, SLIPPED_IN_REFRESH, Slip, UnreadableDirectory, harness,
    harness_reading, harness_with, here, settings, subject,
};
use login::domain::people::person::Person;
use login::domain::provider::device::Decision;
use login::port::driving::provider::device_flow::DeviceFlow;
use login::port::driving::provider::introspection::{
    Introspected, Introspection, IntrospectionError,
};
use login::port::driving::provider::tokens::{TokenAnswer, TokenError, TokenRequest, Tokens};
use login::use_case::provider::Provider;
use login_adapter_memory::{MemoryGrantStore, RecordingTokenSigning};

/// The tokens `client_id`, a device client, gets for subject 1 with `scope`, approved at [`NOW`].
#[cfg(test)]
async fn tokens(provider: &Provider, client_id: &str, scope: &str) -> TokenAnswer {
    let started = provider
        .start(client_id, Some(scope), here(), NOW)
        .await
        .unwrap();
    provider
        .decide(
            &started.user_code.to_string(),
            Decision::Approve(subject(1)),
            NOW,
        )
        .await
        .unwrap();
    provider
        .exchange(
            TokenRequest::DeviceCode {
                client_id: Some(client_id),
                device_code: Some(started.device_code.as_str()),
            },
            NOW,
        )
        .await
        .unwrap()
}

/// The token request of `client_id` refreshing with `token`, narrowing to `scope` where given.
#[cfg(test)]
fn refresh<'a>(client_id: &'a str, token: &'a str, scope: Option<&'a str>) -> TokenRequest<'a> {
    TokenRequest::RefreshToken {
        client_id: Some(client_id),
        refresh_token: Some(token),
        scope,
    }
}

/// Whether `token` introspects as active at `now`.
#[cfg(test)]
async fn is_active(provider: &Provider, token: &str, now: i64) -> bool {
    let introspected = provider
        .introspect(INTROSPECTION.0, INTROSPECTION.1, token, now)
        .await
        .unwrap();
    matches!(introspected, Introspected::Active(_))
}

#[tokio::test]
async fn a_refresh_token_is_issued_only_with_offline_access() {
    let harness = harness();
    let provider = &harness.provider;

    assert_eq!(tokens(provider, "ch", "openid").await.refresh_token, None);
    assert!(
        tokens(provider, "ch", "openid offline_access")
            .await
            .refresh_token
            .is_some()
    );
}

#[tokio::test]
async fn a_refresh_token_of_a_suspended_person_is_refused_while_their_grant_stands() {
    let harness = harness();
    let provider = &harness.provider;
    let issued = tokens(provider, "ch", "openid offline_access").await;
    let refresh_token = issued.refresh_token.unwrap();
    // Suspended without the people's use case, so that the grant is not revoked.
    harness.people.put_person(Person {
        subject: subject(1),
        name: "Ada".parse().unwrap(),
        admin: false,
        suspended: true,
        created_at: NOW,
    });

    assert_eq!(
        provider
            .exchange(refresh("ch", refresh_token.as_str(), None), NOW + 10)
            .await,
        Err(TokenError::InvalidGrant)
    );
}

#[tokio::test]
async fn nothing_is_issued_to_a_person_suspended_after_their_standing_was_read() {
    // The directory names nobody suspended, as one read before the suspension; the store that
    // keeps the grants knows.
    let grants = Arc::new(MemoryGrantStore::new());
    let provider = Provider::new(
        grants.clone(),
        Arc::new(RecordingTokenSigning::new()),
        harness().people,
        settings(),
    );
    let kept = tokens(&provider, "ch", "openid offline_access").await;
    let refresh_token = kept.refresh_token.unwrap();
    let started = provider.start("ch", None, here(), NOW).await.unwrap();
    let approved = Decision::Approve(subject(1));
    provider
        .decide(&started.user_code.to_string(), approved, NOW)
        .await
        .unwrap();

    grants.suspend(&subject(1));

    let polled = TokenRequest::DeviceCode {
        client_id: Some("ch"),
        device_code: Some(started.device_code.as_str()),
    };
    assert_eq!(
        provider.exchange(polled, NOW + 10).await,
        Err(TokenError::InvalidGrant)
    );
    assert_eq!(
        provider
            .exchange(refresh("ch", refresh_token.as_str(), None), NOW + 10)
            .await,
        Err(TokenError::InvalidGrant)
    );
    // The control: once the suspension ends, a grant is kept for them again.
    grants.unsuspend(&subject(1));
    assert!(
        tokens(&provider, "ch", "openid offline_access")
            .await
            .refresh_token
            .is_some()
    );
}

#[tokio::test]
async fn nothing_is_issued_where_the_suspensions_cannot_be_read() {
    let provider = harness_reading(Arc::new(UnreadableDirectory));
    let started = provider.start("ch", None, here(), NOW).await.unwrap();
    provider
        .decide(
            &started.user_code.to_string(),
            Decision::Approve(subject(1)),
            NOW,
        )
        .await
        .unwrap();

    let answer = provider
        .exchange(
            TokenRequest::DeviceCode {
                client_id: Some("ch"),
                device_code: Some(started.device_code.as_str()),
            },
            NOW,
        )
        .await;

    assert!(matches!(answer, Err(TokenError::Directory(_))));
}

#[tokio::test]
async fn each_refresh_rotates_the_token_and_a_reused_one_revokes_the_grant() {
    let harness = harness();
    let provider = &harness.provider;
    let first = tokens(provider, "ch", "openid offline_access").await;
    let first_refresh = first.refresh_token.unwrap();

    let second = provider
        .exchange(refresh("ch", first_refresh.as_str(), None), NOW + 10)
        .await
        .unwrap();
    let second_refresh = second.refresh_token.clone().unwrap();
    assert_ne!(second_refresh, first_refresh);
    assert_eq!(second.scope.to_string(), "openid offline_access");
    assert!(is_active(provider, &second.access_token, NOW + 10).await);
    assert!(is_active(provider, &first.access_token, NOW + 10).await);

    assert_eq!(
        provider
            .exchange(refresh("ch", first_refresh.as_str(), None), NOW + 20)
            .await,
        Err(TokenError::InvalidGrant)
    );
    assert!(!is_active(provider, &second.access_token, NOW + 20).await);
    assert!(!is_active(provider, &first.access_token, NOW + 20).await);
    assert_eq!(
        provider
            .exchange(refresh("ch", second_refresh.as_str(), None), NOW + 30)
            .await,
        Err(TokenError::InvalidGrant)
    );
}

#[tokio::test]
async fn a_refresh_that_loses_the_rotation_to_another_use_revokes_the_grant() {
    let harness = harness_with(Slip::RefreshUsed);
    let provider = &harness.provider;
    let first = tokens(provider, "ch", "openid offline_access").await;
    let first_refresh = first.refresh_token.unwrap();

    assert_eq!(
        provider
            .exchange(refresh("ch", first_refresh.as_str(), None), NOW + 10)
            .await,
        Err(TokenError::InvalidGrant)
    );
    assert!(!is_active(provider, &first.access_token, NOW + 10).await);
    assert_eq!(
        provider
            .exchange(refresh("ch", SLIPPED_IN_REFRESH, None), NOW + 20)
            .await,
        Err(TokenError::InvalidGrant)
    );
}

#[tokio::test]
async fn a_refresh_narrows_the_scope_and_never_widens_it() {
    let harness = harness();
    let provider = &harness.provider;
    let narrow = tokens(provider, "ch", "openid offline_access").await;
    let wide = tokens(provider, "ch", "offline_access").await;

    let narrowed = provider
        .exchange(
            refresh(
                "ch",
                narrow.refresh_token.unwrap().as_str(),
                Some("offline_access"),
            ),
            NOW,
        )
        .await
        .unwrap();
    assert_eq!(narrowed.scope.to_string(), "offline_access");
    let signed = harness.signing.signed();
    assert_eq!(
        signed.last().map(|claims| claims.scope.to_string()),
        Some("offline_access".to_owned())
    );

    assert_eq!(
        provider
            .exchange(
                refresh(
                    "ch",
                    wide.refresh_token.unwrap().as_str(),
                    Some("openid offline_access")
                ),
                NOW
            )
            .await,
        Err(TokenError::InvalidScope)
    );
}

#[tokio::test]
async fn a_refresh_token_works_only_for_its_client_and_within_its_lifetime() {
    let harness = harness();
    let provider = &harness.provider;
    let answer = tokens(provider, "ch", "openid offline_access").await;
    let token = answer.refresh_token.unwrap();
    let expired = tokens(provider, "ch", "openid offline_access")
        .await
        .refresh_token
        .unwrap();

    assert_eq!(
        provider
            .exchange(refresh("desktop", token.as_str(), None), NOW)
            .await,
        Err(TokenError::InvalidGrant)
    );
    assert_eq!(
        provider
            .exchange(refresh("ch", expired.as_str(), None), NOW + 30 * 24 * 3_600)
            .await,
        Err(TokenError::InvalidGrant)
    );
    assert!(
        provider
            .exchange(
                refresh("ch", token.as_str(), None),
                NOW + 30 * 24 * 3_600 - 1
            )
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn an_active_token_introspects_with_its_claims_until_it_expires() {
    let harness = harness();
    let provider = &harness.provider;
    let answer = tokens(provider, "ch", "openid").await;

    let introspected = provider
        .introspect(
            INTROSPECTION.0,
            INTROSPECTION.1,
            &answer.access_token,
            NOW + 3_599,
        )
        .await
        .unwrap();
    let Introspected::Active(claims) = introspected else {
        panic!("the token is active: {introspected:?}");
    };
    assert_eq!(claims.issuer.as_str(), ISSUER);
    assert_eq!(claims.audience.as_str(), AUDIENCE);
    assert_eq!(claims.subject, subject(1));
    assert_eq!(claims.client_id.as_str(), "ch");
    assert_eq!(claims.scope.to_string(), "openid");
    assert_eq!((claims.issued_at, claims.expires_at), (NOW, NOW + 3_600));
    assert_eq!(harness.signing.signed().last(), Some(&claims));

    assert!(!is_active(provider, &answer.access_token, NOW + 3_600).await);
    assert!(!is_active(provider, "readable.not-issued", NOW).await);
}

#[tokio::test]
async fn introspection_is_refused_to_a_client_that_does_not_authenticate() {
    let harness = harness();
    let provider = &harness.provider;
    let answer = tokens(provider, "ch", "openid").await;

    for (id, secret) in [(INTROSPECTION.0, "wrong"), ("ch", INTROSPECTION.1)] {
        assert_eq!(
            provider
                .introspect(id, secret, &answer.access_token, NOW)
                .await,
            Err(IntrospectionError::Unauthenticated)
        );
    }
    assert!(is_active(provider, &answer.access_token, NOW).await);
}

#[tokio::test]
async fn revoking_a_refresh_token_even_a_rotated_one_ends_every_token_of_its_grant() {
    for revokes_the_rotated in [false, true] {
        let harness = harness();
        let provider = &harness.provider;
        let first = tokens(provider, "ch", "openid offline_access").await;
        let other = tokens(provider, "ch", "openid offline_access").await;
        let first_token = first.refresh_token.as_ref().unwrap().as_str();
        let second = provider
            .exchange(refresh("ch", first_token, None), NOW + 1)
            .await
            .unwrap();
        let second_token = second.refresh_token.as_ref().unwrap().as_str();
        let revoked = if revokes_the_rotated {
            first_token
        } else {
            second_token
        };

        assert_eq!(provider.revoke(Some("ch"), Some(revoked)).await, Ok(()));

        for token in [&first.access_token, &second.access_token] {
            assert!(!is_active(provider, token, NOW + 2).await);
        }
        assert_eq!(
            provider
                .exchange(refresh("ch", second_token, None), NOW + 2)
                .await
                .err(),
            Some(TokenError::InvalidGrant)
        );
        // The control: another grant of the same person and client stands.
        assert!(is_active(provider, &other.access_token, NOW + 2).await);
        let other = other.refresh_token.as_ref().unwrap().as_str();
        let refreshed = provider.exchange(refresh("ch", other, None), NOW + 2).await;
        assert!(refreshed.is_ok(), "{refreshed:?}");
    }
}

#[tokio::test]
async fn revoking_another_clients_token_or_no_refresh_token_revokes_nothing_and_is_answered_alike()
{
    let harness = harness();
    let provider = &harness.provider;
    let issued = tokens(provider, "ch", "openid offline_access").await;
    let token = issued.refresh_token.as_ref().unwrap().as_str();

    for (client_id, token) in [
        ("web", token),
        ("ch", issued.access_token.as_str()),
        ("ch", "never-issued"),
    ] {
        assert_eq!(provider.revoke(Some(client_id), Some(token)).await, Ok(()));
    }

    assert!(is_active(provider, &issued.access_token, NOW + 1).await);
    let refreshed = provider.exchange(refresh("ch", token, None), NOW + 1).await;
    assert!(refreshed.is_ok(), "{refreshed:?}");
    assert_eq!(
        provider.revoke(Some("no-such-client"), Some(token)).await,
        Err(TokenError::InvalidClient)
    );
    for (client_id, token) in [(None, Some(token)), (Some("ch"), None)] {
        assert!(matches!(
            provider.revoke(client_id, token).await,
            Err(TokenError::InvalidRequest(_))
        ));
    }
}
