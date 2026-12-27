//! The people's state in PostgreSQL, operation by operation.

#[cfg(test)]
pub mod common;

use std::time::Duration;

use common::TestDatabase;
use login::domain::people::attempt::{AttemptKey, AttemptLimit, RequestSource};
use login::domain::people::invitation::Invitation;
use login::domain::people::person::Person;
use login::domain::people::session::SessionStart;
use login::domain::provider::id::{ID_RANDOM_BYTES, Subject};
use login::domain::provider::secret::SecretHash;
use login::port::driven::people::people_store::{PeopleStore, StandingChange};
use login::port::driven::provider::directory::Directory;
use login_adapter_postgres::{LoginDatabase, LoginDatabaseOptions, PostgresPeopleStore};
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection};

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

/// The admin every test's database holds.
#[cfg(test)]
fn admin() -> Subject {
    ADMIN.parse().unwrap()
}

/// The lowercase hex of `hash`, as a `bytea` literal spells it after `\x`.
#[cfg(test)]
fn hex(hash: &SecretHash) -> String {
    hash.as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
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

/// The key recoveries from `address` are counted under.
///
/// # Panics
///
/// Where `address` is not an IP address.
#[cfg(test)]
fn recovery(address: &str) -> AttemptKey {
    AttemptKey::recovery(RequestSource::from(
        address.parse::<std::net::IpAddr>().unwrap(),
    ))
}

/// The key a recovery from 10.0.0.1 is counted under.
#[cfg(test)]
fn attempt() -> AttemptKey {
    recovery("10.0.0.1")
}

/// A session of `token` ending at `NOW + 50`.
#[cfg(test)]
fn session(token: &str) -> SessionStart {
    SessionStart {
        token: SecretHash::of(token),
        authenticated_at: NOW - 3,
        expires_at: NOW + 50,
        passkey: None,
        signed_in_for: Some(SecretHash::of("request")),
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
            .redeem_recovery_code(
                &SecretHash::of("old-1"),
                &session("session-1"),
                &attempt(),
                NOW
            )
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
            .redeem_recovery_code(
                &SecretHash::of("old-1"),
                &session("session-2"),
                &attempt(),
                NOW
            )
            .await,
        Ok(None)
    );

    store
        .replace_recovery_codes(&admin, &[SecretHash::of("new-1")])
        .await
        .unwrap();
    assert_eq!(
        store
            .redeem_recovery_code(
                &SecretHash::of("old-2"),
                &session("session-3"),
                &attempt(),
                NOW
            )
            .await,
        Ok(None)
    );
    assert_eq!(
        store
            .redeem_recovery_code(
                &SecretHash::of("new-1"),
                &session("session-4"),
                &attempt(),
                NOW
            )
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
            .redeem_recovery_code(&SecretHash::of(code), &session(token), &attempt(), NOW)
            .await
            .unwrap();
    }

    let (kept, _) = store
        .session(&SecretHash::of("session-1"), NOW + 49)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.authenticated_at, Some(NOW - 3));
    assert_eq!(kept.signed_in_for, Some(SecretHash::of("request")));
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
async fn a_suspension_forgets_sessions_and_invitations_revokes_grants_and_refuses_sign_in_until_it_ends()
 {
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
    database
        .run(&format!(
            "insert into login.grants (id, subject, client_id, scope, expires_at) \
             values ('019b1f5e-a400-7a0a-8a0a-0b0b0b0b0b0b', '{ada}', 'ch', 'openid', {})",
            NOW + 100
        ))
        .await;
    // What Ada approved, and what nobody has decided yet, which is no one's to forget.
    let approve = format!(
        "insert into login.device_authorizations \
           (device_code_hash, user_code, client_id, scope, expires_at, poll_interval, subject) \
           values ('a', 'BCDFGHJK', 'ch', 'openid', {0}, 5, '{ada}'), \
                  ('b', 'LMNPQRST', 'ch', 'openid', {0}, 5, null) \
           on conflict do nothing; \
         insert into login.authorization_codes \
           (code_hash, client_id, redirect_uri, code_challenge, scope, subject, expires_at) \
           values ('c', 'web', 'https://app.example/', 'x', 'openid', '{ada}', {0})",
        NOW + 100
    );
    let only_the_undecided = "do $$ begin \
           if exists (select from login.authorization_codes) \
             or (select array_agg(user_code) from login.device_authorizations) \
               <> array['LMNPQRST'] \
           then raise exception 'not what the suspension should leave'; \
           end if; \
         end $$";
    database.run(&approve).await;
    let only_revoked_grants = "do $$ begin \
           if exists (select from login.grants where not revoked) \
           then raise exception 'a grant of the suspended person stands'; \
           end if; \
         end $$";

    assert_eq!(
        store.suspend(&admin(), &ada).await,
        Ok(StandingChange::Made)
    );
    assert_eq!(store.suspended(&ada).await, Ok(true));
    assert!(store.person(&ada).await.unwrap().unwrap().suspended);
    assert_eq!(
        store.session(&SecretHash::of("ada-session"), NOW).await,
        Ok(None)
    );
    assert_eq!(
        store
            .redeem_recovery_code(
                &SecretHash::of("ada-code"),
                &session("ada-2"),
                &attempt(),
                NOW
            )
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
    database.run(only_revoked_grants).await;
    database.run(only_the_undecided).await;

    // An approval whose session was read before the suspension is recorded beside it.
    database.run(&approve).await;
    assert_eq!(
        store.unsuspend(&admin(), &ada).await,
        Ok(StandingChange::Made)
    );
    database.run(only_the_undecided).await;
    database.run(only_revoked_grants).await;
    assert_eq!(store.suspended(&ada).await, Ok(false));
    assert_eq!(
        store.session(&SecretHash::of("ada-session"), NOW).await,
        Ok(None)
    );
    assert_eq!(
        store
            .redeem_recovery_code(
                &SecretHash::of("ada-code"),
                &session("ada-3"),
                &attempt(),
                NOW
            )
            .await,
        Ok(Some(ada))
    );
    assert_eq!(
        store.suspend(&admin(), &subject(9)).await,
        Ok(StandingChange::UnknownPerson)
    );
    assert_eq!(
        store.unsuspend(&admin(), &subject(9)).await,
        Ok(StandingChange::UnknownPerson)
    );
    assert_eq!(store.suspended(&subject(9)).await, Ok(false));
}

#[tokio::test]
async fn only_a_kept_admin_not_suspended_suspends_or_unsuspends() {
    let (store, database) = store().await;
    let ada = subject(1);
    let bob = subject(2);
    database
        .run(&format!(
            "insert into login.people (subject, name, admin, suspended, created_at) values \
             ('{ada}', 'Ada', true, true, {NOW}), ('{bob}', 'Bob', false, false, {NOW})"
        ))
        .await;

    for change in [
        store.suspend(&ada, &bob).await,
        store.unsuspend(&ada, &ada).await,
        store.suspend(&subject(9), &bob).await,
    ] {
        assert_eq!(change, Ok(StandingChange::ActorNotInGoodStanding));
    }
    assert_eq!(
        store.suspend(&bob, &admin()).await,
        Ok(StandingChange::ActorNotAdmin)
    );
    assert_eq!(
        store.unsuspend(&bob, &ada).await,
        Ok(StandingChange::ActorNotAdmin)
    );
    assert_eq!(store.suspended(&ada).await, Ok(true));
    assert_eq!(store.suspended(&bob).await, Ok(false));
    assert_eq!(store.suspended(&admin()).await, Ok(false));
}

#[tokio::test]
async fn a_recovery_code_or_an_invitation_beside_a_suspension_waits_for_it_and_is_refused() {
    let (store, database) = store().await;
    let ada = subject(1);
    database
        .run(&format!(
            "insert into login.people (subject, name, admin, created_at) \
             values ('{ada}', 'Ada', true, {NOW}); \
             insert into login.recovery_codes (code_hash, subject) \
             values ('\\x{}', '{ada}')",
            hex(&SecretHash::of("ada-code"))
        ))
        .await;
    let mut suspending = PgConnection::connect(&database.url()).await.unwrap();
    // A suspension that has made its change and not yet committed.
    suspending.execute("begin").await.unwrap();
    suspending
        .execute(AssertSqlSafe(format!(
            "update login.people set suspended = true where subject = '{ada}'"
        )))
        .await
        .unwrap();
    let redeeming = {
        let store = store.clone();
        tokio::spawn(async move {
            store
                .redeem_recovery_code(
                    &SecretHash::of("ada-code"),
                    &session("ada-session"),
                    &attempt(),
                    NOW,
                )
                .await
        })
    };
    let inviting = {
        let store = store.clone();
        tokio::spawn(async move {
            let by_ada = Invitation {
                invited_by: Some(ada),
                ..invitation("invite-bob", "Bob")
            };
            store.put_invitation(&by_ada, NOW).await
        })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!redeeming.is_finished(), "the redemption did not wait");
    assert!(!inviting.is_finished(), "the invitation did not wait");

    suspending.execute("commit").await.unwrap();

    assert_eq!(redeeming.await.unwrap(), Ok(None));
    assert_eq!(inviting.await.unwrap(), Ok(false));
    database
        .run(
            "do $$ begin \
               if exists (select from login.sessions) or exists (select from login.invitations) \
               then raise exception 'a session or an invitation outlived the suspension'; \
               end if; \
             end $$",
        )
        .await;
}

#[tokio::test]
async fn attempts_are_admitted_up_to_the_limit_within_the_window_and_one_is_withdrawn() {
    let (store, _database) = store().await;
    let limit = AttemptLimit { max: 2, window: 60 };
    let key = recovery("10.0.0.1");
    let other = recovery("10.0.0.2");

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
                    .admit_attempt(&recovery(&format!("10.0.1.{source}")), limit, NOW)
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
                    .admit_attempt(&recovery("10.0.0.1"), limit, NOW)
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

#[tokio::test]
async fn admitting_forgets_the_expired_attempts_of_every_key() {
    let (store, database) = store().await;
    let limit = AttemptLimit { max: 5, window: 60 };
    let (expired, within) = (recovery("10.0.0.1"), recovery("10.0.0.2"));
    store.admit_attempt(&expired, limit, NOW).await.unwrap();
    store.admit_attempt(&within, limit, NOW + 30).await.unwrap();

    store
        .admit_attempt(&recovery("10.0.0.3"), limit, NOW + 60)
        .await
        .unwrap();
    database
        .run(&format!(
            "do $$ begin \
               if exists (select 1 from login.attempts where key = '{}') then \
                 raise exception 'the expired attempt of another key was kept'; \
               end if; \
               if not exists (select 1 from login.attempts where key = '{}') then \
                 raise exception 'an attempt within its window was forgotten'; \
               end if; \
             end $$",
            expired.as_str(),
            within.as_str()
        ))
        .await;
}

#[tokio::test]
async fn two_concurrent_replacements_of_codes_leave_one_set() {
    let (_, database) = store().await;
    let pooled = LoginDatabase::connect(LoginDatabaseOptions {
        url: &database.url(),
        pool_size: 4,
        acquire_timeout: Duration::from_secs(10),
        statement_timeout: Duration::from_secs(10),
    })
    .await
    .unwrap();
    let store = PostgresPeopleStore::new(&pooled);
    let admin: Subject = ADMIN.parse().unwrap();
    store
        .replace_recovery_codes(&admin, &[SecretHash::of("old")])
        .await
        .unwrap();
    // A transaction holds the old code, so both replacements are under way before either deletes.
    let mut holder = PgConnection::connect(&database.url()).await.unwrap();
    holder.execute("begin").await.unwrap();
    holder
        .execute("select 1 from login.recovery_codes for update")
        .await
        .unwrap();
    let replacements: Vec<_> = ["first", "second"]
        .into_iter()
        .map(|set| {
            let store = store.clone();
            tokio::spawn(async move {
                let codes = [
                    SecretHash::of(&format!("{set}-1")),
                    SecretHash::of(&format!("{set}-2")),
                ];
                store.replace_recovery_codes(&admin, &codes).await
            })
        })
        .collect();
    let mut watcher = PgConnection::connect(&database.url()).await.unwrap();
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "select count(*) from pg_stat_activity \
             where datname = current_database() and wait_event_type = 'Lock'",
        )
        .fetch_one(&mut watcher)
        .await
        .unwrap();
        if waiting == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    holder.execute("commit").await.unwrap();
    for replacement in replacements {
        replacement.await.unwrap().unwrap();
    }

    let kept: i64 = sqlx::query_scalar("select count(*) from login.recovery_codes")
        .fetch_one(&mut watcher)
        .await
        .unwrap();
    assert_eq!(kept, 2);
}

/// The number of this test's connections waiting for a lock, as `watcher` sees them.
#[cfg(test)]
async fn waiting_for_locks(watcher: &mut PgConnection) -> i64 {
    sqlx::query_scalar(
        "select count(*) from pg_stat_activity \
         where datname = current_database() and wait_event_type = 'Lock'",
    )
    .fetch_one(watcher)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_redemption_beside_a_replacement_of_the_same_codes_waits_for_it_rather_than_deadlock() {
    let (_, database) = store().await;
    let pooled = LoginDatabase::connect(LoginDatabaseOptions {
        url: &database.url(),
        pool_size: 4,
        acquire_timeout: Duration::from_secs(10),
        statement_timeout: Duration::from_secs(10),
    })
    .await
    .unwrap();
    let store = PostgresPeopleStore::new(&pooled);
    store
        .replace_recovery_codes(&admin(), &[SecretHash::of("code")])
        .await
        .unwrap();
    // A transaction holds the admin's row, so the replacement waits for it first and the
    // redemption after it, and both take the row in that order once it is let go.
    let mut holder = PgConnection::connect(&database.url()).await.unwrap();
    holder.execute("begin").await.unwrap();
    holder
        .execute(AssertSqlSafe(format!(
            "select 1 from login.people where subject = '{ADMIN}' for no key update"
        )))
        .await
        .unwrap();
    let mut watcher = PgConnection::connect(&database.url()).await.unwrap();
    let replacing = store.clone();
    let replacement = tokio::spawn(async move {
        replacing
            .replace_recovery_codes(&admin(), &[SecretHash::of("new")])
            .await
    });
    while waiting_for_locks(&mut watcher).await < 1 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let redeeming = store.clone();
    let redemption = tokio::spawn(async move {
        redeeming
            .redeem_recovery_code(&SecretHash::of("code"), &session("taken"), &attempt(), NOW)
            .await
    });
    while waiting_for_locks(&mut watcher).await < 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    holder.execute("commit").await.unwrap();

    replacement.await.unwrap().unwrap();
    // The replacement took the code first, so the redemption finds none.
    assert_eq!(redemption.await.unwrap(), Ok(None));
    assert_eq!(
        store
            .redeem_recovery_code(&SecretHash::of("new"), &session("new"), &attempt(), NOW)
            .await,
        Ok(Some(admin()))
    );
}

#[tokio::test]
async fn a_redemption_whose_withdrawal_fails_keeps_the_code_and_starts_no_session() {
    let (store, database) = store().await;
    let admin: Subject = ADMIN.parse().unwrap();
    store
        .replace_recovery_codes(&admin, &[SecretHash::of("code")])
        .await
        .unwrap();
    let limit = AttemptLimit { max: 5, window: 60 };
    store.admit_attempt(&attempt(), limit, NOW).await.unwrap();
    database
        .run(
            "create function login.refuse_withdrawal() returns trigger language plpgsql as \
             $$ begin raise exception 'withdrawals fail'; end $$",
        )
        .await;
    database
        .run(
            "create trigger refuse_withdrawal before delete on login.attempts \
             for each row execute function login.refuse_withdrawal()",
        )
        .await;

    assert!(
        store
            .redeem_recovery_code(
                &SecretHash::of("code"),
                &session("refused"),
                &attempt(),
                NOW
            )
            .await
            .is_err()
    );
    assert_eq!(
        store.session(&SecretHash::of("refused"), NOW).await,
        Ok(None)
    );
    // The control: once withdrawals work, the same code signs in.
    database
        .run("drop trigger refuse_withdrawal on login.attempts")
        .await;
    assert_eq!(
        store
            .redeem_recovery_code(&SecretHash::of("code"), &session("taken"), &attempt(), NOW)
            .await,
        Ok(Some(admin))
    );
}

#[tokio::test]
async fn every_person_is_read_with_their_standing() {
    let (store, database) = store().await;
    let ada = subject(1);
    database
        .run(&format!(
            "insert into login.people (subject, name, admin, suspended, created_at) \
             values ('{ada}', 'Ada', false, true, {NOW})"
        ))
        .await;

    let mut people = store.people().await.unwrap();
    people.sort_by_key(|person| person.name.as_str().to_owned());

    let read: Vec<_> = people
        .iter()
        .map(|person| (person.subject, person.admin, person.suspended))
        .collect();
    assert_eq!(read, [(ada, false, true), (admin(), true, false)]);
}
