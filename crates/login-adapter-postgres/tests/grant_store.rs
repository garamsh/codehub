//! The provider's state in PostgreSQL, operation by operation.

#[cfg(test)]
pub mod common;

use std::time::Duration;

use common::TestDatabase;
use login::domain::provider::code_challenge::CodeChallenge;
use login::domain::provider::device::{Decision, DeviceAuthorization, DeviceRequest, DeviceState};
use login::domain::provider::grant::{AccessToken, AuthorizationCode, Grant, RefreshToken};
use login::domain::provider::id::{GrantId, ID_RANDOM_BYTES, Subject};
use login::domain::provider::secret::SecretHash;
use login::domain::provider::user_code::UserCode;
use login::port::driven::provider::grant_store::{CodeRedemption, GrantStore, GrantStoreError};
use login_adapter_postgres::PostgresGrantStore;
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection};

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
async fn a_poll_waits_for_a_concurrent_one_and_reads_its_time() {
    let (store, database) = store().await;
    store
        .put_device_authorization(&device("device-1", "BCDFGHJK"), NOW)
        .await
        .unwrap();
    let mut other = PgConnection::connect(&database.url()).await.unwrap();
    other.execute("begin").await.unwrap();
    other
        .execute(
            "update login.device_authorizations set last_polled_at = 1800000005 \
             where user_code = 'BCDFGHJK'",
        )
        .await
        .unwrap();

    let polling = tokio::spawn({
        let store = store.clone();
        async move {
            store
                .poll_device_authorization(&SecretHash::of("device-1"), NOW + 6)
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!polling.is_finished());
    other.execute("commit").await.unwrap();

    let polled = polling.await.unwrap().unwrap();
    assert_eq!(polled.and_then(|kept| kept.last_polled_at), Some(NOW + 5));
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

/// An authorization code of `web` for subject 1, hashing from `code`, expiring at `NOW + 60`.
#[cfg(test)]
fn authorization_code(code: &str) -> AuthorizationCode {
    AuthorizationCode {
        code: SecretHash::of(code),
        client_id: "web".parse().unwrap(),
        redirect_uri: "https://app.example.com/callback".parse().unwrap(),
        challenge: CodeChallenge::from_stored("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM")
            .unwrap(),
        scope: "openid".parse().unwrap(),
        subject: subject(1),
        nonce: Some("n-1".to_owned()),
        authenticated_at: Some(NOW - 5),
        expires_at: NOW + 60,
    }
}

#[tokio::test]
async fn an_authorization_code_is_redeemed_once_and_expired_ones_are_forgotten() {
    let (store, database) = store().await;
    let code = authorization_code("code-1");
    store.put_authorization_code(&code, NOW).await.unwrap();

    assert_eq!(
        store
            .redeem_authorization_code(&SecretHash::of("code-1"))
            .await,
        Ok(CodeRedemption::Redeemed(code.clone()))
    );
    assert_eq!(
        store
            .redeem_authorization_code(&SecretHash::of("code-1"))
            .await,
        Ok(CodeRedemption::PresentedAgain)
    );
    assert_eq!(
        store
            .redeem_authorization_code(&SecretHash::of("code-0"))
            .await,
        Ok(CodeRedemption::Unknown)
    );

    let later = AuthorizationCode {
        expires_at: NOW + 120,
        ..authorization_code("code-2")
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
async fn a_code_presented_again_revokes_its_grant_and_keeps_another_from_being_created() {
    let (store, _database) = store().await;
    for code in ["code-1", "code-2"] {
        store
            .put_authorization_code(&authorization_code(code), NOW)
            .await
            .unwrap();
        store
            .redeem_authorization_code(&SecretHash::of(code))
            .await
            .unwrap();
    }
    let first = grant(1, NOW + 100);
    let create = |kept: Grant, token: &'static str, code: &'static str| {
        let store = store.clone();
        async move {
            store
                .create_grant(
                    &kept,
                    None,
                    &access(token, &kept, NOW + 100),
                    Some(&SecretHash::of(code)),
                    NOW,
                )
                .await
                .unwrap()
        }
    };
    assert!(create(first.clone(), "access-1", "code-1").await);
    assert!(!create(grant(2, NOW + 100), "access-2", "code-1").await);
    assert_eq!(
        store.access_token(&SecretHash::of("access-2")).await,
        Ok(None)
    );

    assert_eq!(
        store
            .redeem_authorization_code(&SecretHash::of("code-1"))
            .await,
        Ok(CodeRedemption::PresentedAgain)
    );
    let introspected = store
        .access_token(&SecretHash::of("access-1"))
        .await
        .unwrap();
    assert_eq!(introspected.map(|(_, kept)| kept.revoked), Some(true));

    assert_eq!(
        store
            .redeem_authorization_code(&SecretHash::of("code-2"))
            .await,
        Ok(CodeRedemption::PresentedAgain)
    );
    assert!(!create(grant(3, NOW + 100), "access-3", "code-2").await);
    assert_eq!(
        store.access_token(&SecretHash::of("access-3")).await,
        Ok(None)
    );
}

#[tokio::test]
async fn a_grant_reads_back_with_its_tokens() {
    let (store, _database) = store().await;
    let kept = grant(1, NOW + 1_000);
    let refresh_token = refresh("refresh-1", &kept, NOW + 1_000);
    let access_token = access("access-1", &kept, NOW + 100);
    store
        .create_grant(&kept, Some(&refresh_token), &access_token, None, NOW)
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
            None,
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
                None,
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
            None,
            NOW,
        )
        .await
        .unwrap();
    store
        .create_grant(
            &new,
            None,
            &access("access-new", &new, NOW + 1_000),
            None,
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
            None,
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

#[tokio::test]
async fn a_pending_authorization_is_found_by_its_user_code_until_it_is_decided_or_expires() {
    let (store, _database) = store().await;
    store
        .put_device_authorization(&device("device-1", "BCDFGHJK"), NOW)
        .await
        .unwrap();
    store
        .put_device_authorization(&device("device-2", "CDFGHJKL"), NOW)
        .await
        .unwrap();
    let code: UserCode = "BCDFGHJK".parse().unwrap();
    let other: UserCode = "CDFGHJKL".parse().unwrap();

    let found = store
        .pending_device_authorization(&code, NOW)
        .await
        .unwrap();
    assert_eq!(
        found,
        Some(DeviceRequest {
            user_code: code,
            client_id: device("device-1", "BCDFGHJK").client_id,
            scope: device("device-1", "BCDFGHJK").scope,
        })
    );
    assert_eq!(
        store
            .pending_device_authorization(&"DFGHJKLM".parse().unwrap(), NOW)
            .await,
        Ok(None)
    );
    assert_eq!(
        store.pending_device_authorization(&other, NOW + 600).await,
        Ok(None)
    );
    store
        .decide_device_authorization(&code, Decision::Deny, NOW)
        .await
        .unwrap();
    assert_eq!(
        store.pending_device_authorization(&code, NOW).await,
        Ok(None)
    );
    // The control: the other, undecided, is still found before it expires.
    assert!(
        store
            .pending_device_authorization(&other, NOW + 599)
            .await
            .unwrap()
            .is_some()
    );
}

/// Whether a connection of `database` waits for a lock within ten seconds.
#[cfg(test)]
async fn one_waits_for_a_lock(database: &TestDatabase) -> bool {
    let mut watcher = PgConnection::connect(&database.url()).await.unwrap();
    for _ in 0..1_000 {
        let waiting: i64 = sqlx::query_scalar(
            "select count(*) from pg_stat_activity \
             where datname = current_database() and wait_event_type = 'Lock'",
        )
        .fetch_one(&mut watcher)
        .await
        .unwrap();
        if waiting > 0 {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

/// Subject 1 kept as a person of `database`, and a connection that suspended them and has not
/// committed, as a suspension that has not reached their grants yet.
#[cfg(test)]
async fn suspending(database: &TestDatabase) -> PgConnection {
    let ada = subject(1);
    database
        .run(&format!(
            "insert into login.people (subject, name, admin, created_at) \
             values ('{ada}', 'Ada', false, {NOW})"
        ))
        .await;
    let mut suspending = PgConnection::connect(&database.url()).await.unwrap();
    suspending.execute("begin").await.unwrap();
    suspending
        .execute(AssertSqlSafe(format!(
            "update login.people set suspended = true where subject = '{ada}'"
        )))
        .await
        .unwrap();
    suspending
}

#[tokio::test]
async fn a_grant_created_beside_a_suspension_waits_for_it_and_is_not_kept() {
    let (store, database) = store().await;
    let mut suspending = suspending(&database).await;
    let grant = grant(1, NOW + 100);
    let creating = {
        let (store, grant) = (store.clone(), grant.clone());
        tokio::spawn(async move {
            store
                .create_grant(
                    &grant,
                    Some(&refresh("refresh", &grant, NOW + 100)),
                    &access("access", &grant, NOW + 100),
                    None,
                    NOW,
                )
                .await
        })
    };
    assert!(one_waits_for_a_lock(&database).await, "it did not wait");

    suspending.execute("commit").await.unwrap();

    assert_eq!(creating.await.unwrap(), Ok(false));
    assert_eq!(
        store.refresh_token(&SecretHash::of("refresh")).await,
        Ok(None)
    );
    assert_eq!(
        store.access_token(&SecretHash::of("access")).await,
        Ok(None)
    );
}

#[tokio::test]
async fn a_refresh_beside_a_suspension_waits_for_it_and_rotates_nothing() {
    let (store, database) = store().await;
    let grant = grant(1, NOW + 100);
    assert_eq!(
        store
            .create_grant(
                &grant,
                Some(&refresh("first", &grant, NOW + 100)),
                &access("access", &grant, NOW + 100),
                None,
                NOW,
            )
            .await,
        Ok(true)
    );
    let mut suspending = suspending(&database).await;
    let rotating = {
        let (store, grant) = (store.clone(), grant.clone());
        tokio::spawn(async move {
            store
                .rotate_refresh_token(
                    &SecretHash::of("first"),
                    &refresh("second", &grant, NOW + 200),
                    &access("access-2", &grant, NOW + 200),
                    NOW,
                )
                .await
        })
    };
    assert!(one_waits_for_a_lock(&database).await, "it did not wait");

    suspending.execute("commit").await.unwrap();

    assert_eq!(rotating.await.unwrap(), Ok(false));
    assert_eq!(
        store.refresh_token(&SecretHash::of("second")).await,
        Ok(None)
    );
    let (first, _) = store
        .refresh_token(&SecretHash::of("first"))
        .await
        .unwrap()
        .unwrap();
    assert!(!first.used);
}

#[tokio::test]
async fn a_refresh_beside_a_revocation_of_its_grant_waits_for_it_and_rotates_nothing() {
    let (store, database) = store().await;
    let grant = grant(1, NOW + 100);
    assert_eq!(
        store
            .create_grant(
                &grant,
                Some(&refresh("first", &grant, NOW + 100)),
                &access("access", &grant, NOW + 100),
                None,
                NOW,
            )
            .await,
        Ok(true)
    );
    // Not committed yet, so the refresh reads a grant that stands and marks its token used, then
    // waits for the grant's row.
    let mut revoking = PgConnection::connect(&database.url()).await.unwrap();
    revoking.execute("begin").await.unwrap();
    revoking
        .execute(AssertSqlSafe(format!(
            "update login.grants set revoked = true where id = '{}'",
            grant.id
        )))
        .await
        .unwrap();
    let rotating = {
        let (store, grant) = (store.clone(), grant.clone());
        tokio::spawn(async move {
            store
                .rotate_refresh_token(
                    &SecretHash::of("first"),
                    &refresh("second", &grant, NOW + 200),
                    &access("access-2", &grant, NOW + 200),
                    NOW,
                )
                .await
        })
    };
    assert!(one_waits_for_a_lock(&database).await, "it did not wait");

    revoking.execute("commit").await.unwrap();

    assert_eq!(rotating.await.unwrap(), Ok(false));
    assert_eq!(
        store.refresh_token(&SecretHash::of("second")).await,
        Ok(None)
    );
    assert_eq!(
        store.access_token(&SecretHash::of("access-2")).await,
        Ok(None)
    );
}

#[tokio::test]
async fn a_code_the_version_before_kept_redeems_without_a_nonce_or_a_sign_in_time() {
    let (store, database) = store().await;
    // As the version before migration 0005 writes one, naming none of its columns.
    let hash: String = SecretHash::of("old")
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    database
        .run(&format!(
            "insert into login.authorization_codes \
             (code_hash, client_id, redirect_uri, code_challenge, scope, subject, expires_at) \
             values ('\\x{hash}', 'web', 'https://app.example.com/callback', \
               'E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM', 'openid', '{}', {})",
            subject(1),
            NOW + 60
        ))
        .await;

    assert_eq!(
        store
            .redeem_authorization_code(&SecretHash::of("old"))
            .await,
        Ok(CodeRedemption::Redeemed(AuthorizationCode {
            nonce: None,
            authenticated_at: None,
            ..authorization_code("old")
        }))
    );
}
