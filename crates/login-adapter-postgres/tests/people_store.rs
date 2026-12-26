//! The people's state in PostgreSQL, operation by operation.

#[cfg(test)]
pub mod common;

use std::time::Duration;

use common::TestDatabase;
use login::domain::people::attempt::{AttemptKey, AttemptLimit};
use login::domain::people::invitation::Invitation;
use login::domain::people::person::Person;
use login::domain::people::session::SessionStart;
use login::domain::provider::id::{ID_RANDOM_BYTES, Subject};
use login::domain::provider::secret::SecretHash;
use login::port::driven::people::people_store::PeopleStore;
use login::port::driven::provider::suspensions::Suspensions;
use login_adapter_postgres::{LoginDatabase, LoginDatabaseOptions, PostgresPeopleStore};

/// The Unix time the tests start at.
const NOW: i64 = 1_800_000_000;

/// The subject of the admin every test's database holds.
const ADMIN: &str = "019b1f5e-a400-7a0a-8a0a-0a0a0a0a0a0a";

/// A store over a migrated database holding the admin [`ADMIN`], and the database, which lives as
/// long as the test holds it.
#[cfg(test)]
async fn store() -> (PostgresPeopleStore, TestDatabase) {
    let database = TestDatabase::new().await;
    let connected = database.connect().await;
    connected.migrate().await.unwrap();
    database
        .run(&format!(
            "insert into login.people (subject, name, admin, created_at) \
             values ('{ADMIN}', 'Admin', true, {NOW})"
        ))
        .await;
    (PostgresPeopleStore::new(&connected), database)
}

/// A subject drawn from `seed`.
#[cfg(test)]
fn subject(seed: u8) -> Subject {
    Subject::new_v7(1_766_000_000_000, [seed; ID_RANDOM_BYTES])
}

/// The admin's invitation of `token` for a person called `name`, expiring at `NOW + 100`.
#[cfg(test)]
fn invitation(token: &str, name: &str) -> Invitation {
    Invitation {
        token: SecretHash::of(token),
        name: name.parse().unwrap(),
        admin: false,
        invited_by: Some(ADMIN.parse().unwrap()),
        expires_at: NOW + 100,
    }
}

/// A session of `token` ending at `NOW + 50`.
#[cfg(test)]
fn session(token: &str) -> SessionStart {
    SessionStart {
        token: SecretHash::of(token),
        expires_at: NOW + 50,
    }
}

#[tokio::test]
async fn an_invitation_is_accepted_once_into_a_signed_in_person_with_codes() {
    let (store, database) = store().await;
    store
        .put_invitation(&invitation("invite-1", "Ada"), NOW)
        .await
        .unwrap();
    store
        .put_invitation(&invitation("invite-2", "Late"), NOW)
        .await
        .unwrap();
    let codes = [SecretHash::of("code-1"), SecretHash::of("code-2")];

    let accepted = store
        .accept_invitation(
            &SecretHash::of("invite-1"),
            &subject(1),
            &codes,
            &session("session-1"),
            NOW + 1,
        )
        .await
        .unwrap();
    let ada = Person {
        subject: subject(1),
        name: "Ada".parse().unwrap(),
        admin: false,
        suspended: false,
        created_at: NOW + 1,
    };
    assert_eq!(accepted, Some(ada.clone()));
    assert_eq!(store.person(&subject(1)).await, Ok(Some(ada.clone())));
    let (kept, person) = store
        .session(&SecretHash::of("session-1"), NOW + 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (kept.subject, kept.expires_at, person),
        (subject(1), NOW + 50, ada)
    );

    let again = store
        .accept_invitation(
            &SecretHash::of("invite-1"),
            &subject(2),
            &[],
            &session("session-2"),
            NOW + 1,
        )
        .await;
    assert_eq!(again, Ok(None));
    let late = store
        .accept_invitation(
            &SecretHash::of("invite-2"),
            &subject(3),
            &[],
            &session("session-3"),
            NOW + 100,
        )
        .await;
    assert_eq!(late, Ok(None));
    assert_eq!(store.person(&subject(3)).await, Ok(None));

    store
        .put_invitation(&invitation("invite-4", "Next"), NOW + 100)
        .await
        .unwrap();
    database
        .run(
            "do $$ begin \
               if (select count(*) from login.invitations) <> 1 then \
                 raise exception 'the expired invitation was kept'; \
               end if; \
             end $$",
        )
        .await;
}

#[tokio::test]
async fn a_recovery_code_is_redeemed_once_for_a_session_and_replaced_codes_are_gone() {
    let (store, _database) = store().await;
    let admin: Subject = ADMIN.parse().unwrap();
    store
        .replace_recovery_codes(&admin, &[SecretHash::of("old-1"), SecretHash::of("old-2")])
        .await
        .unwrap();

    assert_eq!(
        store
            .redeem_recovery_code(&SecretHash::of("old-1"), &session("session-1"), NOW)
            .await,
        Ok(Some(admin))
    );
    assert!(
        store
            .session(&SecretHash::of("session-1"), NOW)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        store
            .redeem_recovery_code(&SecretHash::of("old-1"), &session("session-2"), NOW)
            .await,
        Ok(None)
    );

    store
        .replace_recovery_codes(&admin, &[SecretHash::of("new-1")])
        .await
        .unwrap();
    assert_eq!(
        store
            .redeem_recovery_code(&SecretHash::of("old-2"), &session("session-3"), NOW)
            .await,
        Ok(None)
    );
    assert_eq!(
        store
            .redeem_recovery_code(&SecretHash::of("new-1"), &session("session-4"), NOW)
            .await,
        Ok(Some(admin))
    );
}

#[tokio::test]
async fn a_session_reads_back_until_it_ends_or_is_ended() {
    let (store, _database) = store().await;
    let admin: Subject = ADMIN.parse().unwrap();
    store
        .replace_recovery_codes(
            &admin,
            &[SecretHash::of("code-1"), SecretHash::of("code-2")],
        )
        .await
        .unwrap();
    for (code, token) in [("code-1", "session-1"), ("code-2", "session-2")] {
        store
            .redeem_recovery_code(&SecretHash::of(code), &session(token), NOW)
            .await
            .unwrap();
    }

    assert!(
        store
            .session(&SecretHash::of("session-1"), NOW + 49)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        store.session(&SecretHash::of("session-1"), NOW + 50).await,
        Ok(None)
    );
    store
        .end_session(&SecretHash::of("session-2"))
        .await
        .unwrap();
    assert_eq!(
        store.session(&SecretHash::of("session-2"), NOW).await,
        Ok(None)
    );
}

#[tokio::test]
async fn an_invitation_no_person_made_is_kept_and_accepted() {
    let (store, _database) = store().await;
    let first = Invitation {
        invited_by: None,
        admin: true,
        ..invitation("invite-first", "First")
    };

    assert_eq!(store.put_invitation(&first, NOW).await, Ok(true));
    let accepted = store
        .accept_invitation(
            &SecretHash::of("invite-first"),
            &subject(1),
            &[],
            &session("session-1"),
            NOW + 1,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(accepted.admin);
}

#[tokio::test]
async fn a_suspension_forgets_sessions_and_invitations_and_refuses_sign_in_until_it_ends() {
    let (store, database) = store().await;
    store
        .put_invitation(
            &Invitation {
                admin: true,
                ..invitation("invite-ada", "Ada")
            },
            NOW,
        )
        .await
        .unwrap();
    let ada = subject(1);
    store
        .accept_invitation(
            &SecretHash::of("invite-ada"),
            &ada,
            &[SecretHash::of("ada-code")],
            &session("ada-session"),
            NOW,
        )
        .await
        .unwrap()
        .unwrap();
    let by_ada = Invitation {
        invited_by: Some(ada),
        ..invitation("invite-bob", "Bob")
    };
    assert_eq!(store.put_invitation(&by_ada, NOW).await, Ok(true));

    assert_eq!(store.suspend(&ada).await, Ok(true));
    assert_eq!(store.suspended(&ada).await, Ok(true));
    assert!(store.person(&ada).await.unwrap().unwrap().suspended);
    assert_eq!(
        store.session(&SecretHash::of("ada-session"), NOW).await,
        Ok(None)
    );
    assert_eq!(
        store
            .redeem_recovery_code(&SecretHash::of("ada-code"), &session("ada-2"), NOW)
            .await,
        Ok(None)
    );
    assert_eq!(
        store
            .accept_invitation(
                &SecretHash::of("invite-bob"),
                &subject(2),
                &[],
                &session("bob-session"),
                NOW,
            )
            .await,
        Ok(None)
    );
    let again = Invitation {
        invited_by: Some(ada),
        ..invitation("invite-carol", "Carol")
    };
    assert_eq!(store.put_invitation(&again, NOW).await, Ok(false));
    database
        .run(
            "do $$ begin \
               if exists (select from login.sessions) or exists (select from login.invitations) \
               then raise exception 'the suspension left a session or an invitation'; \
               end if; \
             end $$",
        )
        .await;

    assert_eq!(store.unsuspend(&ada).await, Ok(true));
    assert_eq!(store.suspended(&ada).await, Ok(false));
    assert_eq!(
        store.session(&SecretHash::of("ada-session"), NOW).await,
        Ok(None)
    );
    assert_eq!(
        store
            .redeem_recovery_code(&SecretHash::of("ada-code"), &session("ada-3"), NOW)
            .await,
        Ok(Some(ada))
    );
    assert_eq!(store.suspend(&subject(9)).await, Ok(false));
    assert_eq!(store.unsuspend(&subject(9)).await, Ok(false));
    assert_eq!(store.suspended(&subject(9)).await, Ok(false));
}

#[tokio::test]
async fn attempts_are_admitted_up_to_the_limit_within_the_window_and_one_is_withdrawn() {
    let (store, _database) = store().await;
    let limit = AttemptLimit { max: 2, window: 60 };
    let key = AttemptKey::recovery("10.0.0.1");
    let other = AttemptKey::recovery("10.0.0.2");

    assert_eq!(store.admit_attempt(&key, limit, NOW).await, Ok(true));
    assert_eq!(store.admit_attempt(&key, limit, NOW + 1).await, Ok(true));
    assert_eq!(store.admit_attempt(&key, limit, NOW + 2).await, Ok(false));
    assert_eq!(store.admit_attempt(&other, limit, NOW + 2).await, Ok(true));
    assert_eq!(store.admit_attempt(&key, limit, NOW + 60).await, Ok(true));
    assert_eq!(store.admit_attempt(&key, limit, NOW + 60).await, Ok(false));

    store.withdraw_attempt(&key, NOW + 30).await.unwrap();
    assert_eq!(store.admit_attempt(&key, limit, NOW + 60).await, Ok(false));
    store.withdraw_attempt(&key, NOW + 60).await.unwrap();
    assert_eq!(store.admit_attempt(&key, limit, NOW + 60).await, Ok(true));
    assert_eq!(store.admit_attempt(&key, limit, NOW + 60).await, Ok(false));
}

#[tokio::test]
async fn a_withdrawal_takes_back_one_attempt_and_leaves_the_others_counted() {
    let (store, _database) = store().await;
    let limit = AttemptLimit { max: 3, window: 60 };
    let key = AttemptKey::user_code(&subject(1));
    for _ in 0..3 {
        assert_eq!(store.admit_attempt(&key, limit, NOW).await, Ok(true));
    }

    store.withdraw_attempt(&key, NOW).await.unwrap();
    assert_eq!(store.admit_attempt(&key, limit, NOW).await, Ok(true));
    assert_eq!(store.admit_attempt(&key, limit, NOW).await, Ok(false));
}

#[tokio::test]
async fn concurrent_attempts_together_pass_no_further_than_the_limit() {
    let (_, database) = store().await;
    let pooled = LoginDatabase::connect(LoginDatabaseOptions {
        url: &database.url(),
        pool_size: 8,
        acquire_timeout: Duration::from_secs(10),
        statement_timeout: Duration::from_secs(10),
    })
    .await
    .unwrap();
    let store = PostgresPeopleStore::new(&pooled);
    let limit = AttemptLimit { max: 3, window: 60 };
    // Every connection is opened first, so that the attempts below run at once rather than each
    // waiting for a connection of its own.
    let warming: Vec<_> = (0..8)
        .map(|source| {
            let store = store.clone();
            tokio::spawn(async move {
                store
                    .admit_attempt(
                        &AttemptKey::recovery(&format!("10.0.1.{source}")),
                        limit,
                        NOW,
                    )
                    .await
                    .unwrap()
            })
        })
        .collect();
    for warm in warming {
        assert!(warm.await.unwrap());
    }

    let attempts: Vec<_> = (0..16)
        .map(|_| {
            let store = store.clone();
            tokio::spawn(async move {
                store
                    .admit_attempt(&AttemptKey::recovery("10.0.0.1"), limit, NOW)
                    .await
                    .unwrap()
            })
        })
        .collect();
    let mut admitted = 0;
    for attempt in attempts {
        admitted += usize::from(attempt.await.unwrap());
    }

    assert_eq!(admitted, 3);
}
