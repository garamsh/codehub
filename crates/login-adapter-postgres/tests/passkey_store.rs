//! The passkeys' state in PostgreSQL, operation by operation, and the session a passkey's sign-in
//! starts through the people store.

#[cfg(test)]
pub mod common;

use std::time::Duration;

use common::TestDatabase;
use login::domain::passkey::ceremony::{CHALLENGE_BYTES, Challenge, PendingCeremony, Purpose};
use login::domain::passkey::credential::{Credential, CredentialId, Transports};
use login::domain::passkey::public_key::CredentialPublicKey;
use login::domain::people::session::SessionStart;
use login::domain::provider::id::{ID_RANDOM_BYTES, Subject};
use login::domain::provider::secret::SecretHash;
use login::port::driven::passkey::passkey_store::{Deletion, PasskeyStore};
use login::port::driven::people::people_store::{PeopleStore, StandingChange};
use login_adapter_postgres::{
    LoginDatabase, LoginDatabaseOptions, PostgresPasskeyStore, PostgresPeopleStore,
};
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection};

/// The Unix time the tests start at.
const NOW: i64 = 1_800_000_000;

/// The subject of the person every test's database holds.
const ADA: &str = "019b1f5e-a400-7a0a-8a0a-0a0a0a0a0a0a";

/// The Ed25519 COSE_Key of the YubiKey 5 Bio recorded by webauthn-rs-core 0.6.3 (crates.io),
/// `src/core.rs`, `test_yk5bio_fallback_alg_attest_none`.
const COSE_KEY: &str =
    "a4010103272006215820281ddea108fe242a858022d32e3b5aa794d817f691563832ad36b75ce04f3915";

/// The two stores over a migrated database holding the person [`ADA`], and the database, which
/// lives as long as the test holds it.
#[cfg(test)]
async fn stores() -> (PostgresPasskeyStore, PostgresPeopleStore, TestDatabase) {
    let database = TestDatabase::new().await;
    let connected = database.connect().await;
    connected.migrate().await.unwrap();
    database
        .run(&format!(
            "insert into login.people (subject, name, admin, created_at) \
             values ('{ADA}', 'Ada', false, {NOW})"
        ))
        .await;
    (
        PostgresPasskeyStore::new(&connected),
        PostgresPeopleStore::new(&connected),
        database,
    )
}

#[cfg(test)]
fn ada() -> Subject {
    ADA.parse().unwrap()
}

#[cfg(test)]
fn ceremony(key: &str, seed: u8, purpose: Purpose, expires_at: i64) -> PendingCeremony {
    PendingCeremony {
        key: SecretHash::of(key),
        challenge: Challenge::from_random([seed; CHALLENGE_BYTES]),
        purpose,
        expires_at,
    }
}

#[cfg(test)]
fn credential(id: u8, subject: Subject) -> Credential {
    let key: Vec<u8> = (0..COSE_KEY.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&COSE_KEY[at..at + 2], 16).unwrap())
        .collect();
    Credential {
        id: CredentialId::try_from(vec![id; 16]).unwrap(),
        subject,
        public_key: CredentialPublicKey::from_encoded(&key).unwrap(),
        sign_count: 0,
        backup_eligible: true,
        backed_up: false,
        aaguid: [
            0xd8, 0x52, 0x2d, 0x9f, 0x57, 0x5b, 0x48, 0x66, 0x88, 0xa9, 0xba, 0x99, 0xfa, 0x02,
            0xf3, 0x5b,
        ],
        transports: Transports::try_from(vec![
            "usb".to_owned(),
            "a-transport-of-later-browsers".to_owned(),
        ])
        .unwrap(),
        name: "Ada's key".parse().unwrap(),
        created_at: NOW,
    }
}

#[tokio::test]
async fn a_ceremony_is_taken_once_and_not_once_it_expired() {
    let (store, _, _database) = stores().await;
    let registration = ceremony("session", 1, Purpose::Register(ada()), NOW + 10);
    let sign_in = ceremony("ceremony", 2, Purpose::SignIn, NOW + 10);
    store.put_ceremony(&registration, NOW).await.unwrap();
    store.put_ceremony(&sign_in, NOW).await.unwrap();

    assert_eq!(
        store
            .take_ceremony(&SecretHash::of("session"), NOW + 9)
            .await,
        Ok(Some(registration))
    );
    assert_eq!(
        store
            .take_ceremony(&SecretHash::of("session"), NOW + 9)
            .await,
        Ok(None)
    );
    assert_eq!(
        store
            .take_ceremony(&SecretHash::of("ceremony"), NOW + 10)
            .await,
        Ok(None)
    );
}

#[tokio::test]
async fn a_ceremony_replaces_the_one_under_its_key_and_the_expired_are_forgotten() {
    let (store, _, database) = stores().await;
    store
        .put_ceremony(&ceremony("old", 1, Purpose::SignIn, NOW + 5), NOW)
        .await
        .unwrap();
    store
        .put_ceremony(
            &ceremony("session", 1, Purpose::Register(ada()), NOW + 10),
            NOW,
        )
        .await
        .unwrap();
    let again = ceremony("session", 2, Purpose::Register(ada()), NOW + 20);
    store.put_ceremony(&again, NOW + 5).await.unwrap();

    database
        .run(
            "do $$ begin \
               if (select count(*) from login.passkey_ceremonies) <> 1 then \
                 raise exception 'an expired or replaced ceremony was kept'; \
               end if; \
             end $$",
        )
        .await;
    assert_eq!(
        store
            .take_ceremony(&SecretHash::of("session"), NOW + 6)
            .await,
        Ok(Some(again))
    );
}

#[tokio::test]
async fn a_passkey_reads_back_and_its_id_is_kept_once() {
    let (store, _, database) = stores().await;
    let kept = credential(1, ada());
    assert_eq!(store.put_credential(&kept).await, Ok(true));
    assert_eq!(store.credential(&kept.id).await, Ok(Some(kept.clone())));
    assert_eq!(store.credentials(&ada()).await, Ok(vec![kept.clone()]));

    let other: Subject = Subject::new_v7(1_766_000_000_000, [3; ID_RANDOM_BYTES]);
    database
        .run(&format!(
            "insert into login.people (subject, name, admin, created_at) \
             values ('{other}', 'Grace', false, {NOW})"
        ))
        .await;
    assert_eq!(store.put_credential(&credential(1, other)).await, Ok(false));
    assert_eq!(store.credential(&kept.id).await, Ok(Some(kept)));
    assert_eq!(store.put_credential(&credential(2, other)).await, Ok(true));
    assert_eq!(store.credentials(&other).await.unwrap().len(), 1);
    assert_eq!(
        store
            .credential(&CredentialId::try_from(vec![9; 16]).unwrap())
            .await,
        Ok(None)
    );
}

#[tokio::test]
async fn the_counter_advances_only_from_the_value_it_holds() {
    let (_, _, database) = stores().await;
    let pooled = LoginDatabase::connect(LoginDatabaseOptions {
        url: &database.url(),
        pool_size: 8,
        acquire_timeout: Duration::from_secs(10),
        statement_timeout: Duration::from_secs(10),
    })
    .await
    .unwrap();
    let store = PostgresPasskeyStore::new(&pooled);
    let kept = credential(1, ada());
    store.put_credential(&kept).await.unwrap();

    assert_eq!(
        store.advance_sign_count(&kept.id, 0, 3, true).await,
        Ok(true)
    );
    assert_eq!(
        store.advance_sign_count(&kept.id, 0, 4, false).await,
        Ok(false)
    );
    let advanced = store.credential(&kept.id).await.unwrap().unwrap();
    assert_eq!(advanced.sign_count, 3);
    // The backup state is the advance's, and the refused one changed nothing.
    assert!(advanced.backed_up);

    let advances: Vec<_> = (4..12)
        .map(|to| {
            let store = store.clone();
            let id = kept.id.clone();
            tokio::spawn(async move { store.advance_sign_count(&id, 3, to, true).await.unwrap() })
        })
        .collect();
    let mut advanced = 0;
    for advance in advances {
        advanced += usize::from(advance.await.unwrap());
    }
    assert_eq!(advanced, 1);
}

#[tokio::test]
async fn a_session_is_started_only_for_a_kept_person_not_suspended() {
    let (_, people, database) = stores().await;
    let start = |token: &str| SessionStart {
        token: SecretHash::of(token),
        authenticated_at: NOW,
        expires_at: NOW + 100,
        passkey: None,
        signed_in_for: None,
    };

    assert_eq!(
        people.start_session(&ada(), &start("one"), NOW).await,
        Ok(true)
    );
    assert!(
        people
            .session(&SecretHash::of("one"), NOW)
            .await
            .unwrap()
            .is_some()
    );

    let unknown = Subject::new_v7(1_766_000_000_000, [4; ID_RANDOM_BYTES]);
    assert_eq!(
        people.start_session(&unknown, &start("two"), NOW).await,
        Ok(false)
    );
    let admin = Subject::new_v7(1_766_000_000_000, [5; ID_RANDOM_BYTES]);
    database
        .run(&format!(
            "insert into login.people (subject, name, admin, created_at) \
             values ('{admin}', 'Admin', true, {NOW})"
        ))
        .await;
    assert_eq!(
        people.suspend(&admin, &ada()).await,
        Ok(StandingChange::Made)
    );
    assert_eq!(
        people.start_session(&ada(), &start("three"), NOW).await,
        Ok(false)
    );
    assert_eq!(
        people.unsuspend(&admin, &ada()).await,
        Ok(StandingChange::Made)
    );
    assert_eq!(
        people.start_session(&ada(), &start("four"), NOW).await,
        Ok(true)
    );
}

/// A session of `token` signed in with the passkey `passkey` where given.
#[cfg(test)]
fn session(token: &str, passkey: Option<&Credential>) -> SessionStart {
    SessionStart {
        token: SecretHash::of(token),
        authenticated_at: NOW,
        expires_at: NOW + 100,
        passkey: passkey.map(|credential| credential.id.clone()),
        signed_in_for: None,
    }
}

#[tokio::test]
async fn a_passkey_is_renamed_and_deleted_only_by_its_person_and_ends_its_sessions() {
    let (store, people, _database) = stores().await;
    let (lost, kept) = (credential(1, ada()), credential(2, ada()));
    for credential in [&lost, &kept] {
        assert_eq!(store.put_credential(credential).await, Ok(true));
    }
    for (token, passkey) in [("lost", Some(&lost)), ("kept", Some(&kept)), ("code", None)] {
        assert_eq!(
            people
                .start_session(&ada(), &session(token, passkey), NOW)
                .await,
            Ok(true)
        );
    }
    let other = Subject::new_v7(1_766_000_000_000, [3; ID_RANDOM_BYTES]);
    let name = "Lost phone".parse().unwrap();

    assert_eq!(
        store.rename_credential(&other, &lost.id, &name).await,
        Ok(false)
    );
    assert_eq!(
        store.delete_credential(&other, &lost.id).await,
        Ok(Deletion::Unknown)
    );
    assert_eq!(
        store.rename_credential(&ada(), &lost.id, &name).await,
        Ok(true)
    );
    let renamed = store.credential(&lost.id).await.unwrap().unwrap();
    assert_eq!(renamed.name, name);
    assert_eq!(
        store.delete_credential(&ada(), &lost.id).await,
        Ok(Deletion::Deleted)
    );

    assert_eq!(store.credentials(&ada()).await, Ok(vec![kept]));
    for (token, is_kept) in [("lost", false), ("kept", true), ("code", true)] {
        let read = people.session(&SecretHash::of(token), NOW).await.unwrap();
        assert_eq!(read.is_some(), is_kept, "{token}");
    }
    // A sign-in that read the passkey before its deletion starts no session after it.
    assert_eq!(
        people
            .start_session(&ada(), &session("late", Some(&lost)), NOW)
            .await,
        Ok(false)
    );
}

#[tokio::test]
async fn the_last_passkey_is_kept_where_no_recovery_code_is() {
    let (store, people, _database) = stores().await;
    let last = credential(1, ada());
    store.put_credential(&last).await.unwrap();

    assert_eq!(
        store.delete_credential(&ada(), &last.id).await,
        Ok(Deletion::LastWithoutRecoveryCode)
    );
    assert_eq!(store.credentials(&ada()).await.unwrap().len(), 1);

    people
        .replace_recovery_codes(&ada(), &[SecretHash::of("code")])
        .await
        .unwrap();
    assert_eq!(
        store.delete_credential(&ada(), &last.id).await,
        Ok(Deletion::Deleted)
    );
}

#[tokio::test]
async fn a_deletion_waits_for_what_its_persons_row_is_held_for_and_reads_what_it_left() {
    let (_, people, database) = stores().await;
    let connected = database.connect().await;
    let store = PostgresPasskeyStore::new(&connected);
    let last = credential(1, ada());
    store.put_credential(&last).await.unwrap();
    people
        .replace_recovery_codes(&ada(), &[SecretHash::of("code")])
        .await
        .unwrap();
    // A redemption of the one code, which has not committed.
    let mut redeeming = PgConnection::connect(&database.url()).await.unwrap();
    redeeming.execute("begin").await.unwrap();
    redeeming
        .execute(AssertSqlSafe(format!(
            "select 1 from login.people where subject = '{ADA}' for share"
        )))
        .await
        .unwrap();
    redeeming
        .execute("delete from login.recovery_codes")
        .await
        .unwrap();

    let deleting = {
        let (store, id) = (store.clone(), last.id.clone());
        tokio::spawn(async move { store.delete_credential(&ada(), &id).await })
    };
    let mut watcher = PgConnection::connect(&database.url()).await.unwrap();
    let mut waited = false;
    for _ in 0..1_000 {
        let waiting: i64 = sqlx::query_scalar(
            "select count(*) from pg_stat_activity \
             where datname = current_database() and wait_event_type = 'Lock'",
        )
        .fetch_one(&mut watcher)
        .await
        .unwrap();
        waited = waiting > 0;
        if waited || deleting.is_finished() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    redeeming.execute("commit").await.unwrap();

    assert!(waited, "the deletion did not wait");
    assert_eq!(
        deleting.await.unwrap(),
        Ok(Deletion::LastWithoutRecoveryCode)
    );
}
