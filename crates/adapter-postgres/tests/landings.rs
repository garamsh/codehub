//! What a landing reads and writes of the ledger, through the PostgreSQL adapter: the contract
//! scenarios, what a landing waits for, connections that break, and records read back.

#[cfg(test)]
pub mod common;

use std::collections::BTreeSet;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use adapter_postgres::{Database, PostgresLedger};
use app::domain::store::address::Address;
use app::port::driven::checks::owed_checks::OwedChecks;
use app::port::driven::organisation::membership::{Membership, MembershipError, Role};
use app::port::driven::organisation::repository_directory::RepositoryDirectory;
use common::Harness;
use common::proxy::{Fault, Proxy};
use ledger::domain::field::{Count, Text, Time};
use ledger::domain::landing::Landing;
use ledger::domain::lock::LockKey;
use ledger::domain::record::RefPosition;
use ledger::domain::who::{Actor, CHECKS, CODEHUB, Method, Proof};
use ledger::port::driven::landings::{Asked, Changed, Landings, Outcome};
use ledger::port::driven::ledger::{Attempt, LedgerError};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use test_support::contract::Deployment;
use test_support::contract::landings::{self, Rested, acme, id};
use tokio::time::timeout;

#[cfg(test)]
type Setup = landings::Setup<Harness>;

/// How long a step that waits for another may take.
#[cfg(test)]
const BOUND: Duration = Duration::from_secs(30);

#[cfg(test)]
async fn connection(setup: &Setup) -> PgConnection {
    PgConnection::connect(&setup.harness.url()).await.unwrap()
}

/// `setup`'s ledger over connections that go through a proxy.
#[cfg(test)]
async fn through_a_proxy(setup: &Setup) -> (Arc<Proxy>, Arc<PostgresLedger>) {
    let url = setup.harness.url();
    let options = PgConnectOptions::from_str(&url).unwrap();
    let upstream = format!("{}:{}", options.get_host(), options.get_port());
    let proxy = Proxy::start(upstream.clone()).await;
    let database = Database::connect(&proxy.url(&url, &upstream), 2)
        .await
        .unwrap();
    (Arc::new(proxy), Arc::new(PostgresLedger::new(&database)))
}

/// `bob`'s attempt `n` to land the commit `to`, judged.
#[cfg(test)]
async fn judged(setup: &Setup, n: u16, to: u8) -> (Attempt, Landing) {
    let bob = id(setup.bob);
    let attempt = Setup::attempt(bob, n);
    let grounds = setup.grounds(attempt).await;
    (attempt, setup.landing(bob, grounds, to))
}

/// The change of what a landing rests on, as whoever makes it does within a transaction, and the
/// lock that it takes, where it is not the row of `main` itself.
#[cfg(test)]
fn change(rested: Rested, setup: &Setup) -> (Option<LockKey>, String) {
    let permissions = Some(LockKey::permissions("acme"));
    let repository = setup.repository.value();
    let (bob, ada) = (setup.bob, setup.ada);
    let main = format!(
        "update refs set target = decode(repeat('65', 32), 'hex') where repository = {repository}"
    );
    match rested {
        Rested::Main | Rested::Unrecorded => (None, main),
        Rested::Rules => (
            Some(LockKey::rules(i64::try_from(repository).unwrap())),
            format!(
                "insert into ledger.refs (repository, ref, position, last_move) values \
                 ({repository}, 'rules', 1, decode(repeat('01', 32), 'hex'))"
            ),
        ),
        Rested::Term => (
            Some(LockKey::TERM),
            "update ledger.term set term = term + 1".to_owned(),
        ),
        Rested::Grant => (
            permissions,
            format!("delete from grants where principal = '{bob}'"),
        ),
        Rested::TeamMember => (
            permissions,
            format!("delete from team_members where principal = '{bob}'"),
        ),
        Rested::TeamGrant => (permissions, "delete from team_grants".to_owned()),
        Rested::Admin => (
            permissions,
            format!("update members set role = 'member' where principal = '{ada}'"),
        ),
        Rested::Repository => (
            permissions,
            format!("update repositories set deleted_at = 1 where id = {repository}"),
        ),
        Rested::Organisation => (
            permissions,
            "update organisations set deleted_at = 1".to_owned(),
        ),
    }
}

/// Whoever is changing what a landing rests on, a permission taken away among it, is waited for,
/// and the landing then sees what they committed.
#[tokio::test]
async fn a_landing_waits_for_a_change_under_way_and_then_sees_it() {
    for rested in Rested::ALL {
        for commits in [true, false] {
            let setup = Setup::new().await;
            setup.land(1, 1).await;
            let lands = rested.give(&setup).await;
            let attempt = Setup::attempt(lands, 2);
            let landing = setup.landing(lands, setup.grounds(attempt).await, 2);
            let (key, sql) = change(rested, &setup);

            let mut other = connection(&setup).await;
            let mut transaction = other.begin().await.unwrap();
            if let Some(key) = key {
                sqlx::query("select pg_advisory_xact_lock($1, $2)")
                    .bind(key.kind)
                    .bind(key.number)
                    .execute(&mut *transaction)
                    .await
                    .unwrap();
            }
            let changed = sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&mut *transaction)
                .await
                .unwrap();
            assert!(changed.rows_affected() > 0, "{rested:?}");

            let landed = setup.record(attempt, &landing);
            tokio::pin!(landed);
            tokio::select! {
                outcome = &mut landed => panic!("{rested:?} did not wait: {outcome:?}"),
                () = tokio::time::sleep(Duration::from_millis(200)) => {}
            }
            if commits {
                transaction.commit().await.unwrap();
            } else {
                transaction.rollback().await.unwrap();
            }
            let outcome = timeout(BOUND, landed).await.unwrap();
            if commits {
                assert_eq!(outcome, Ok(rested.outcome()), "{rested:?}");
            } else {
                assert!(matches!(outcome, Ok(Outcome::Landed(_))), "{rested:?}");
            }
        }
    }
}

/// Landings on `main` at once, and a server that records nothing among them, leave one move for
/// each and no gap.
#[tokio::test]
async fn landings_at_once_are_in_one_order_without_a_gap() {
    let setup = Arc::new(Setup::new().await);
    let mut landings = tokio::task::JoinSet::new();
    for n in 1..=16_u8 {
        let setup = setup.clone();
        landings.spawn(async move {
            loop {
                let (attempt, landing) = judged(&setup, u16::from(n), n).await;
                match setup.record(attempt, &landing).await.unwrap() {
                    Outcome::Landed(landed) => return landed.position,
                    Outcome::Moved(_) => {}
                    other @ (Outcome::Changed(_) | Outcome::Expired) => panic!("{other:?}"),
                }
            }
        });
    }
    let mut unrecorded = 0;
    for n in 101..=104_u8 {
        let mut swapped = false;
        while !swapped {
            let main = setup.main().await;
            let mut other = connection(&setup).await;
            // As the previous version's swap, whose loss it reads back.
            let rows =
                sqlx::query("update refs set target = $1 where repository = $2 and target = $3")
                    .bind([n; 32].to_vec())
                    .bind(i64::from(setup.of()))
                    .bind(main.map(|main| main.digest().to_vec()))
                    .execute(&mut other)
                    .await
                    .unwrap()
                    .rows_affected();
            swapped = rows == 1;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        unrecorded += 1;
    }
    let landed: BTreeSet<Count> = landings.join_all().await.into_iter().collect();
    assert_eq!((landed.len(), unrecorded), (16, 4));
    // One landing more, for what was moved after the last.
    setup.land(100, 100).await;

    // `moves` holds each to the one before, with no gap.
    let moves = setup.moves().await;
    let by_codehub = moves
        .iter()
        .filter(|movement| movement.record.given.header.who.principal == CODEHUB)
        .count();
    assert_eq!(moves.len(), 17 + by_codehub);
    assert!((1..=4).contains(&by_codehub), "{by_codehub}");
    let mut before = None;
    for movement in &moves {
        assert_eq!(movement.record.given.before, before);
        before = movement.record.given.after;
    }
    assert_eq!(setup.main().await, Some(Address::from_digest([100; 32])));
}

/// Every field a landing's records may hold is read back as it was digested, and the checks of
/// what landed are owed.
#[tokio::test]
async fn what_a_landing_records_is_read_back_as_it_was_digested() {
    let setup = Setup::new().await;
    setup.land(1, 1).await;
    let (attempt, mut landing) = judged(&setup, 2, 2).await;
    let odd = Text::new(b"\xff\"\\\0'".to_vec());
    let at = Time::from_unix_micros(1_767_323_045_123_456).unwrap();
    landing.who.actor = Some(Actor {
        issuer: odd.clone(),
        subject: Text::from("bot"),
    });
    landing.who.session = Some(attempt.id);
    landing.who.proof = Some(Proof {
        method: Method::Bearer.into(),
        issuer: odd.clone(),
        verified_at: at,
        signed_in_at: Some(at),
        for_this: true,
    });
    landing.who.scope = BTreeSet::from([Text::from("read"), odd.clone()]);
    landing.made.tool = Some(odd.clone());
    landing.made.tool_version = Some(Text::from("1.0"));
    landing.work.undoes = Some(RefPosition {
        reference: Text::from("main"),
        position: Count::ONE,
    });
    landing.work.draft.as_mut().unwrap().name = odd;
    landing.edits = None;
    let Ok(Outcome::Landed(landed)) = setup.record(attempt, &landing).await else {
        panic!("did not land");
    };

    let given = &setup.moves().await[1].record.given;
    assert_eq!(given.header.who, landing.who);
    assert_eq!(given.undoes, landing.work.undoes);
    let kept = setup
        .harness
        .ledger()
        .change(setup.of(), landed.arrived.change)
        .await
        .unwrap()
        .unwrap();
    assert!(kept.change.holds() && kept.versions[0].holds());
    assert_eq!(kept.change.record.given.header.who, landing.who);
    assert_eq!(kept.versions[0].record.given.made, landing.made);
    assert_eq!(kept.versions[0].record.first, None);
    assert_eq!(setup.grounds(attempt).await.landed, Some(landed));

    let owed = setup.harness.owed().of(setup.repository).await.unwrap();
    assert_eq!(
        owed,
        BTreeSet::from([[1; 32], [2; 32]].map(Address::from_digest))
    );
}

/// A landing whose connection breaks before the server has it, or after it committed, is sent
/// again and lands once.
#[tokio::test]
async fn a_landing_whose_connection_breaks_lands_once() {
    for fault in [Fault::Request(b"ledger.land"), Fault::Reply(b"landed")] {
        let setup = Setup::new().await;
        let (attempt, landing) = judged(&setup, 1, 1).await;
        let (proxy, ledger) = through_a_proxy(&setup).await;
        proxy.arm(fault);
        let Ok(Outcome::Landed(landed)) = ledger.land(attempt, &landing).await else {
            panic!("did not land");
        };
        assert!(proxy.spent());
        assert_eq!(landed.position, Count::ONE);
        assert_eq!(landed.work, landing.work);
        assert_eq!(setup.moves().await.len(), 1);
    }
}

/// Where every try loses its answer the outcome is not known, and asking again with the attempt
/// says what came of it.
#[tokio::test]
async fn a_landing_whose_answer_never_comes_is_asked_about_again() {
    let setup = Setup::new().await;
    let (attempt, landing) = judged(&setup, 1, 1).await;
    let (proxy, ledger) = through_a_proxy(&setup).await;
    proxy.arm(Fault::Reply(b"landed"));
    let again = proxy.clone();
    let faults = tokio::spawn(async move {
        loop {
            if again.spent() {
                again.arm(Fault::Request(b"ledger.land"));
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    });
    let outcome = timeout(BOUND, ledger.land(attempt, &landing))
        .await
        .unwrap();
    faults.abort();
    assert!(
        matches!(outcome, Err(LedgerError::Unknown(_))),
        "{outcome:?}"
    );
    let landed = setup.grounds(attempt).await.landed.unwrap();
    assert_eq!(landed.name, landing.after.name);
    assert_eq!(setup.moves().await.len(), 1);
}

/// An answer that is not PostgreSQL's leaves the outcome unknown, as a broken connection does: the
/// server committed before it answered.
#[tokio::test]
async fn a_landing_whose_answer_cannot_be_read_has_an_unknown_outcome() {
    let setup = Setup::new().await;
    let (attempt, landing) = judged(&setup, 1, 1).await;
    let (proxy, ledger) = through_a_proxy(&setup).await;
    proxy.arm(Fault::Garbled(b"landed"));

    let outcome = ledger.land(attempt, &landing).await;

    assert!(
        matches!(outcome, Err(LedgerError::Unknown(_))),
        "{outcome:?}"
    );
    assert!(proxy.spent());
    assert!(setup.grounds(attempt).await.landed.is_some());
}

/// A database promoted since the term was taken raises it before a landing is judged, and refuses
/// one judged before.
#[tokio::test]
async fn a_landing_judged_before_a_promotion_is_judged_again() {
    let setup = Setup::new().await;
    let (attempt, landing) = judged(&setup, 1, 1).await;
    assert_eq!(landing.grounds.term.term, Count::ONE);
    sqlx::query("update ledger.term set timeline = timeline - 1")
        .execute(&mut connection(&setup).await)
        .await
        .unwrap();
    assert_eq!(
        setup.record(attempt, &landing).await,
        Ok(Outcome::Changed(Changed::Term))
    );
    let landing = setup.landing(id(setup.bob), setup.grounds(attempt).await, 1);
    assert_eq!(landing.grounds.term.term, Count::new(2).unwrap());
    assert!(matches!(
        setup.record(attempt, &landing).await,
        Ok(Outcome::Landed(_))
    ));
    assert_eq!(setup.moves().await[0].record.term, Count::new(2).unwrap());
    assert_eq!(setup.harness.ledger().takeovers().await.unwrap().len(), 1);
}

/// Nor is the id the checks system states under.
#[tokio::test]
async fn the_checks_systems_id_is_no_principal() {
    let setup = Setup::new().await;
    let mut connection = connection(&setup).await;
    let refused = sqlx::query("insert into principals (id) values ($1::uuid)")
        .bind(CHECKS.to_string())
        .execute(&mut connection)
        .await
        .unwrap_err();
    assert_eq!(
        refused.as_database_error().unwrap().constraint(),
        Some("principals_not_checks")
    );
}

/// The id codehub records its own moves under is nobody who can sign in or be given anything.
#[tokio::test]
async fn codehubs_own_id_is_no_principal() {
    let setup = Setup::new().await;
    let codehub = CODEHUB.to_string();
    let mut connection = connection(&setup).await;
    let make = "insert into principals (id) values ($1::uuid)";
    let refused = sqlx::query(make)
        .bind(&codehub)
        .execute(&mut connection)
        .await
        .unwrap_err();
    assert_eq!(
        refused.as_database_error().unwrap().constraint(),
        Some("principals_not_codehub")
    );
    // The control: the next id is one.
    sqlx::query(make)
        .bind("00000000-0000-7000-8000-000000000002")
        .execute(&mut connection)
        .await
        .unwrap();

    let (membership, by) = (setup.harness.membership(), setup.by());
    let codehub = codehub.parse().unwrap();
    assert!(matches!(
        membership
            .grant_role(&acme(), codehub, Role::Member, &by)
            .await,
        Err(MembershipError::Backend(_))
    ));
    assert_eq!(
        membership
            .add_grant(&acme(), codehub, setup.grant("src"), &by)
            .await,
        Err(MembershipError::NotAMember(codehub))
    );
    let held = setup.grounds(Setup::attempt(CODEHUB, 1)).await.held;
    assert!(!held.admin && held.grants.is_empty());
}

/// An id used in one repository is not another repository's.
#[tokio::test]
async fn an_attempt_is_read_back_only_in_its_own_repository() {
    let setup = Setup::new().await;
    setup.land(1, 1).await;
    let other = setup
        .harness
        .directory()
        .create_repository(&acme(), &"other".parse().unwrap())
        .await
        .unwrap();
    let asked = Asked {
        attempt: Setup::attempt(id(setup.bob), 1),
        repository: Count::new(other.value()).unwrap(),
        organisation: Text::from("acme"),
    };
    assert_eq!(
        setup.harness.landings().grounds(&asked).await,
        Err(LedgerError::AttemptReused)
    );
}

#[tokio::test]
async fn a_landing_is_recorded_whole() {
    landings::a_landing_is_recorded_whole::<Harness>().await;
}

#[tokio::test]
async fn an_attempt_that_landed_answers_what_it_did() {
    landings::an_attempt_that_landed_answers_what_it_did::<Harness>().await;
}

#[tokio::test]
async fn an_attempt_that_did_something_else_is_refused() {
    landings::an_attempt_that_did_something_else_is_refused::<Harness>().await;
}

#[tokio::test]
async fn what_moved_main_without_a_record_is_recorded_as_one_move() {
    landings::what_moved_main_without_a_record_is_recorded_as_one_move::<Harness>().await;
}

#[tokio::test]
async fn a_commit_is_found_by_the_move_it_arrived_with() {
    landings::a_commit_is_found_by_the_move_it_arrived_with::<Harness>().await;
}

#[tokio::test]
async fn the_same_edits_name_the_version_that_had_them_first() {
    landings::the_same_edits_name_the_version_that_had_them_first::<Harness>().await;
}

#[tokio::test]
async fn a_landing_whose_grounds_changed_records_nothing() {
    landings::a_landing_whose_grounds_changed_records_nothing::<Harness>().await;
}

#[tokio::test]
async fn a_landing_whose_main_moved_on_and_back_records_nothing() {
    landings::a_landing_whose_main_moved_on_and_back_records_nothing::<Harness>().await;
}

#[tokio::test]
async fn a_landing_past_its_time_records_nothing() {
    landings::a_landing_past_its_time_records_nothing::<Harness>().await;
}

#[tokio::test]
async fn an_attempt_at_a_revert_is_of_the_landing_it_undoes() {
    landings::an_attempt_at_a_revert_is_of_the_landing_it_undoes::<Harness>().await;
}

#[tokio::test]
async fn only_a_revert_of_codehubs_own_uses_nobodys_permission() {
    landings::only_a_revert_of_codehubs_own_uses_nobodys_permission::<Harness>().await;
}

#[tokio::test]
async fn the_grounds_say_what_the_principal_holds() {
    landings::the_grounds_say_what_the_principal_holds::<Harness>().await;
}

/// How many advisory locks of `key` in `mode` are waited for.
#[cfg(test)]
async fn waiting(connection: &mut PgConnection, key: LockKey, mode: &str) -> i64 {
    sqlx::query_scalar(
        "select count(*) from pg_locks l join pg_database d on d.oid = l.database \
         where d.datname = current_database() and l.locktype = 'advisory' and not l.granted \
         and l.classid::bigint = $1 and l.objid::bigint = $2 and l.mode = $3",
    )
    // `pg_locks` shows a key's integers unsigned.
    .bind(i64::from(u32::from_ne_bytes(key.kind.to_ne_bytes())))
    .bind(i64::from(u32::from_ne_bytes(key.number.to_ne_bytes())))
    .bind(mode)
    .fetch_one(connection)
    .await
    .unwrap()
}

/// A grant taken away while 32 landings that use it run without a pause is not pushed back by the
/// ones that come after it: they stand behind it, and none lands by the grant once it is gone.
#[tokio::test]
async fn a_grant_taken_away_while_32_landings_run_goes_ahead_of_later_ones() {
    const RUNNING: u8 = 32;
    let setup = Arc::new(Setup::new().await);
    let database = Database::connect(&setup.harness.url(), u32::from(RUNNING))
        .await
        .unwrap();
    let ledger = Arc::new(PostgresLedger::new(&database));
    let mut landings = tokio::task::JoinSet::new();
    for n in 1..=RUNNING {
        let (setup, ledger) = (setup.clone(), ledger.clone());
        landings.spawn(async move {
            let bob = id(setup.bob);
            for tried in 0.. {
                let attempt = Setup::attempt(bob, u16::from(n) * 1000 + tried);
                let asked = Asked {
                    attempt,
                    repository: setup.of(),
                    organisation: Text::from("acme"),
                };
                let grounds = ledger.grounds(&asked).await.unwrap();
                if grounds.held.writing(bob, [&b"src/a.txt"[..]]).is_err() {
                    break;
                }
                let mut landing = setup.landing(bob, grounds, n);
                // Each its own, as a server's are, or two bodies would have one digest.
                landing.salt[..2].copy_from_slice(&(u16::from(n) * 1000 + tried).to_be_bytes());
                ledger.land(attempt, &landing).await.unwrap();
            }
        });
    }
    timeout(BOUND, async {
        while setup.moves().await.len() < 20 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(landings.len(), usize::from(RUNNING));

    // One more shared holder, as a landing under way is, holds the removal in its wait until the
    // landings that came after it have been seen to stand behind it.
    let permissions = LockKey::permissions("acme");
    let mut holder = connection(&setup).await;
    let mut held = holder.begin().await.unwrap();
    sqlx::query("select pg_advisory_xact_lock_shared($1, $2)")
        .bind(permissions.kind)
        .bind(permissions.number)
        .execute(&mut *held)
        .await
        .unwrap();
    let removal = tokio::spawn({
        let setup = setup.clone();
        async move {
            setup
                .harness
                .membership()
                .remove_grant(&acme(), setup.bob, &setup.grant("src"), &setup.by())
                .await
        }
    });
    let mut watcher = connection(&setup).await;
    timeout(BOUND, async {
        while waiting(&mut watcher, permissions, "ExclusiveLock").await < 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let asked = setup.moves().await.len();
    // Only a landing that held its lock when the removal asked for it may still land, and each of
    // the 32 has one call under way at most.
    let most = asked + usize::from(RUNNING);
    timeout(BOUND, async {
        while waiting(&mut watcher, permissions, "ShareLock").await < i64::from(RUNNING) {
            let landed = setup.moves().await.len();
            assert!(landed <= most, "{landed} after {asked}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    held.commit().await.unwrap();
    timeout(BOUND, removal).await.unwrap().unwrap().unwrap();
    let landed = setup.moves().await.len();
    assert!(landed <= most, "{landed} after {asked}");
    timeout(BOUND, landings.join_all()).await.unwrap();
    assert_eq!(setup.moves().await.len(), landed);
}
