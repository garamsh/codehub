//! The provider's state in PostgreSQL, operation by operation.

#[cfg(test)]
pub mod common;

use common::TestDatabase;
use login::domain::provider::code_challenge::CodeChallenge;
use login::domain::provider::device::{Decision, DeviceAuthorization, DeviceState};
use login::domain::provider::grant::{AccessToken, AuthorizationCode, Grant, RefreshToken};
use login::domain::provider::id::{GrantId, ID_RANDOM_BYTES, Subject};
use login::domain::provider::secret::SecretHash;
use login::port::driven::provider::grant_store::{GrantStore, GrantStoreError};
use login_adapter_postgres::PostgresGrantStore;

/// The Unix time the tests start at.
const NOW: i64 = 1_800_000_000;

/// A store over a migrated database, and the database, which lives as long as the test holds it.
#[cfg(test)]
async fn store() -> (PostgresGrantStore, TestDatabase) {
    let database = TestDatabase::new().await;
    let connected = database.connect().await;
    connected.migrate().await.unwrap();
    (PostgresGrantStore::new(&connected), database)
}

/// A subject drawn from `seed`.
#[cfg(test)]
fn subject(seed: u8) -> Subject {
    Subject::new_v7(1_766_000_000_000, [seed; ID_RANDOM_BYTES])
}

/// A pending device authorization of `ch` with `device_code` and `user_code`, expiring at
/// `NOW + 600`.
#[cfg(test)]
fn device(device_code: &str, user_code: &str) -> DeviceAuthorization {
    DeviceAuthorization {
        device_code: SecretHash::of(device_code),
        user_code: user_code.parse().unwrap(),
        client_id: "ch".parse().unwrap(),
        scope: "openid offline_access".parse().unwrap(),
        expires_at: NOW + 600,
        interval: 5,
        last_polled_at: None,
        state: DeviceState::Pending,
    }
}

/// A grant of `ch` for subject 1, its id drawn from `seed`, expiring at `expires_at`.
#[cfg(test)]
fn grant(seed: u8, expires_at: i64) -> Grant {
    Grant {
        id: GrantId::new_v7(1_766_000_000_000, [seed; ID_RANDOM_BYTES]),
        subject: subject(1),
        client_id: "ch".parse().unwrap(),
        scope: "openid offline_access".parse().unwrap(),
        expires_at,
        revoked: false,
    }
}

/// The refresh token `token` under `grant`, unused, expiring at `expires_at`.
#[cfg(test)]
fn refresh(token: &str, grant: &Grant, expires_at: i64) -> RefreshToken {
    RefreshToken {
        token: SecretHash::of(token),
        grant_id: grant.id,
        expires_at,
        used: false,
    }
}

/// The access token `token` under `grant`, issued at `NOW` and expiring at `expires_at`.
#[cfg(test)]
fn access(token: &str, grant: &Grant, expires_at: i64) -> AccessToken {
    AccessToken {
        token: SecretHash::of(token),
        grant_id: grant.id,
        token_id: format!("jti-{token}"),
        scope: "openid".parse().unwrap(),
        issued_at: NOW,
        expires_at,
    }
}

#[tokio::test]
async fn a_poll_returns_the_authorization_as_it_stood_and_records_itself() {
    let (store, _database) = store().await;
    let kept = device("device-1", "BCDFGHJK");
    store.put_device_authorization(&kept, NOW).await.unwrap();

    let first = store
        .poll_device_authorization(&SecretHash::of("device-1"), NOW + 1)
        .await
        .unwrap();
    assert_eq!(first, Some(kept.clone()));
    let second = store
        .poll_device_authorization(&SecretHash::of("device-1"), NOW + 7)
        .await
        .unwrap();
    assert_eq!(second.and_then(|kept| kept.last_polled_at), Some(NOW + 1));
    assert_eq!(
        store
            .poll_device_authorization(&SecretHash::of("device-2"), NOW)
            .await,
        Ok(None)
    );
}

#[tokio::test]
async fn a_user_code_is_taken_until_its_authorization_expires() {
    let (store, _database) = store().await;
    store
        .put_device_authorization(&device("device-1", "BCDFGHJK"), NOW)
        .await
        .unwrap();

    assert_eq!(
        store
            .put_device_authorization(&device("device-2", "BCDFGHJK"), NOW + 599)
            .await,
        Err(GrantStoreError::UserCodeTaken)
    );
    assert_eq!(
        store
            .put_device_authorization(&device("device-3", "CDFGHJKL"), NOW + 599)
            .await,
        Ok(())
    );
    assert_eq!(
        store
            .put_device_authorization(&device("device-2", "BCDFGHJK"), NOW + 600)
            .await,
        Ok(())
    );
}

#[tokio::test]
async fn a_decision_is_recorded_once_on_an_authorization_that_has_not_expired() {
    let (store, _database) = store().await;
    store
        .put_device_authorization(&device("device-1", "BCDFGHJK"), NOW)
        .await
        .unwrap();
    store
        .put_device_authorization(&device("device-2", "CDFGHJKL"), NOW)
        .await
        .unwrap();
    let code = "BCDFGHJK".parse().unwrap();
    let late = "CDFGHJKL".parse().unwrap();

    assert_eq!(
        store
            .decide_device_authorization(&late, Decision::Deny, NOW + 600)
            .await,
        Ok(false)
    );
    assert_eq!(
        store
            .decide_device_authorization(&code, Decision::Approve(subject(1)), NOW)
            .await,
        Ok(true)
    );
    assert_eq!(
        store
            .decide_device_authorization(&code, Decision::Deny, NOW)
            .await,
        Ok(false)
    );
    let polled = store
        .poll_device_authorization(&SecretHash::of("device-1"), NOW)
        .await
        .unwrap();
    assert_eq!(
        polled.map(|kept| kept.state),
        Some(DeviceState::Decided(Decision::Approve(subject(1))))
    );
}

#[tokio::test]
async fn only_an_approved_authorization_is_taken_and_only_once() {
    let (store, _database) = store().await;
    for (device_code, user_code) in [
        ("approved", "BCDFGHJK"),
        ("denied", "CDFGHJKL"),
        ("pending", "DFGHJKLM"),
    ] {
        store
            .put_device_authorization(&device(device_code, user_code), NOW)
            .await
            .unwrap();
    }
    store
        .decide_device_authorization(
            &"BCDFGHJK".parse().unwrap(),
            Decision::Approve(subject(1)),
            NOW,
        )
        .await
        .unwrap();
    store
        .decide_device_authorization(&"CDFGHJKL".parse().unwrap(), Decision::Deny, NOW)
        .await
        .unwrap();

    let take = |device_code: &'static str| {
        let store = store.clone();
        async move {
            store
                .take_device_authorization(&SecretHash::of(device_code))
                .await
                .unwrap()
        }
    };
    assert!(!take("denied").await);
    assert!(!take("pending").await);
    assert!(take("approved").await);
    assert!(!take("approved").await);
}

#[tokio::test]
async fn an_authorization_code_reads_back_once_and_expired_ones_are_forgotten() {
    let (store, database) = store().await;
    let code = AuthorizationCode {
        code: SecretHash::of("code-1"),
        client_id: "web".parse().unwrap(),
        redirect_uri: "https://app.example.com/callback".parse().unwrap(),
        challenge: CodeChallenge::from_stored("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM")
            .unwrap(),
        scope: "openid".parse().unwrap(),
        subject: subject(1),
        expires_at: NOW + 60,
    };
    store.put_authorization_code(&code, NOW).await.unwrap();

    assert_eq!(
        store
            .take_authorization_code(&SecretHash::of("code-1"))
            .await,
        Ok(Some(code.clone()))
    );
    assert_eq!(
        store
            .take_authorization_code(&SecretHash::of("code-1"))
            .await,
        Ok(None)
    );

    store.put_authorization_code(&code, NOW).await.unwrap();
    let later = AuthorizationCode {
        code: SecretHash::of("code-2"),
        expires_at: NOW + 120,
        ..code
    };
    store
        .put_authorization_code(&later, NOW + 60)
        .await
        .unwrap();
    database
        .run(
            "do $$ begin \
               if (select count(*) from login.authorization_codes) <> 1 then \
                 raise exception 'the expired code was kept'; \
               end if; \
             end $$",
        )
        .await;
}

#[tokio::test]
async fn a_grant_reads_back_with_its_tokens() {
    let (store, _database) = store().await;
    let kept = grant(1, NOW + 1_000);
    let refresh_token = refresh("refresh-1", &kept, NOW + 1_000);
    let access_token = access("access-1", &kept, NOW + 100);
    store
        .create_grant(&kept, Some(&refresh_token), &access_token, NOW)
        .await
        .unwrap();

    assert_eq!(
        store.refresh_token(&SecretHash::of("refresh-1")).await,
        Ok(Some((refresh_token, kept.clone())))
    );
    assert_eq!(
        store.access_token(&SecretHash::of("access-1")).await,
        Ok(Some((access_token, kept)))
    );
    assert_eq!(
        store.refresh_token(&SecretHash::of("access-1")).await,
        Ok(None)
    );
}

#[tokio::test]
async fn a_refresh_token_rotates_once_and_the_grant_lives_as_long_as_its_newest_token() {
    let (store, _database) = store().await;
    let kept = grant(1, NOW + 1_000);
    store
        .create_grant(
            &kept,
            Some(&refresh("refresh-1", &kept, NOW + 1_000)),
            &access("access-1", &kept, NOW + 100),
            NOW,
        )
        .await
        .unwrap();
    let next = refresh("refresh-2", &kept, NOW + 2_000);
    let next_access = access("access-2", &kept, NOW + 200);

    assert_eq!(
        store
            .rotate_refresh_token(&SecretHash::of("refresh-1"), &next, &next_access, NOW + 50)
            .await,
        Ok(true)
    );
    assert_eq!(
        store
            .rotate_refresh_token(
                &SecretHash::of("refresh-1"),
                &refresh("refresh-3", &kept, NOW + 2_000),
                &access("access-3", &kept, NOW + 200),
                NOW + 60
            )
            .await,
        Ok(false)
    );
    let (used, rotated_grant) = store
        .refresh_token(&SecretHash::of("refresh-1"))
        .await
        .unwrap()
        .unwrap();
    assert!(used.used);
    assert_eq!(rotated_grant.expires_at, NOW + 2_000);
    assert_eq!(
        store.refresh_token(&SecretHash::of("refresh-2")).await,
        Ok(Some((next, rotated_grant)))
    );
    assert!(
        store
            .access_token(&SecretHash::of("access-2"))
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        store.access_token(&SecretHash::of("access-3")).await,
        Ok(None)
    );
}

#[tokio::test]
async fn a_refresh_token_does_not_rotate_once_expired_or_its_grant_revoked() {
    let (store, _database) = store().await;
    let expiring = grant(1, NOW + 1_000);
    let revoked = grant(2, NOW + 1_000);
    for (kept, token) in [(&expiring, "refresh-1"), (&revoked, "refresh-2")] {
        store
            .create_grant(
                kept,
                Some(&refresh(token, kept, NOW + 1_000)),
                &access(&format!("access-{token}"), kept, NOW + 100),
                NOW,
            )
            .await
            .unwrap();
    }
    store.revoke_grant(&revoked.id).await.unwrap();

    let rotate = |used: &'static str, kept: Grant, now: i64| {
        let store = store.clone();
        async move {
            store
                .rotate_refresh_token(
                    &SecretHash::of(used),
                    &refresh(&format!("{used}-next"), &kept, NOW + 2_000),
                    &access(&format!("{used}-access"), &kept, NOW + 200),
                    now,
                )
                .await
                .unwrap()
        }
    };
    assert!(!rotate("refresh-1", expiring.clone(), NOW + 1_000).await);
    assert!(!rotate("refresh-2", revoked.clone(), NOW + 10).await);
    assert!(rotate("refresh-1", expiring, NOW + 999).await);
    let introspected = store
        .access_token(&SecretHash::of("access-refresh-2"))
        .await
        .unwrap();
    assert_eq!(introspected.map(|(_, kept)| kept.revoked), Some(true));
}

#[tokio::test]
async fn an_expired_grant_is_forgotten_with_its_tokens_when_the_next_grant_is_created() {
    let (store, _database) = store().await;
    let old = grant(1, NOW + 100);
    let new = grant(2, NOW + 1_000);
    store
        .create_grant(
            &old,
            Some(&refresh("refresh-old", &old, NOW + 100)),
            &access("access-old", &old, NOW + 100),
            NOW,
        )
        .await
        .unwrap();
    store
        .create_grant(
            &new,
            None,
            &access("access-new", &new, NOW + 1_000),
            NOW + 99,
        )
        .await
        .unwrap();
    assert!(
        store
            .refresh_token(&SecretHash::of("refresh-old"))
            .await
            .unwrap()
            .is_some()
    );

    let newest = grant(3, NOW + 1_000);
    store
        .create_grant(
            &newest,
            None,
            &access("access-newest", &newest, NOW + 1_000),
            NOW + 100,
        )
        .await
        .unwrap();

    assert_eq!(
        store.refresh_token(&SecretHash::of("refresh-old")).await,
        Ok(None)
    );
    assert_eq!(
        store.access_token(&SecretHash::of("access-old")).await,
        Ok(None)
    );
    assert!(
        store
            .access_token(&SecretHash::of("access-new"))
            .await
            .unwrap()
            .is_some()
    );
}
