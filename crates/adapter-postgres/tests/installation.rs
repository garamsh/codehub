//! The installation against PostgreSQL: its own value, the highest repository id its database has
//! issued, and the stamps of the object store's mark (issue #468).

#[cfg(test)]
pub mod common;

use std::sync::Arc;
use std::time::Duration;

use adapter_memory::MemoryObjectStore;
use adapter_postgres::{Database, PostgresBackupSchedule, PostgresInstallation};
use app::port::driven::organisation::backup_schedule::BackupSchedule;
use app::port::driven::organisation::ownership::{Installation, Recorded, Stamp};
use app::use_case::organisation::ownership::{Claimed, NotOwned, Ownership};
use common::Harness;
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection};
use test_support::contract::Deployment;

#[cfg(test)]
async fn installation(harness: &Harness) -> PostgresInstallation {
    PostgresInstallation::new(&Database::connect(&harness.url(), 3).await.unwrap())
}

#[cfg(test)]
async fn recorded(installation: &PostgresInstallation) -> Recorded {
    installation
        .begin()
        .await
        .unwrap()
        .recorded()
        .await
        .unwrap()
}

#[cfg(test)]
async fn execute(harness: &Harness, statement: &str) {
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    connection
        .execute(AssertSqlSafe(statement.to_owned()))
        .await
        .unwrap();
}

#[tokio::test]
async fn is_the_value_its_backups_record_and_each_database_has_its_own() {
    let (one, other) = (Harness::new().await, Harness::new().await);
    let backed_up = PostgresBackupSchedule::new(&Database::connect(&one.url(), 2).await.unwrap())
        .installation()
        .await
        .unwrap();

    let recorded_one = recorded(&installation(&one).await).await;
    assert_eq!(recorded_one.id, backed_up);
    assert_eq!((recorded_one.stamp, recorded_one.next), (None, None));
    assert_ne!(recorded(&installation(&other).await).await.id, backed_up);
}

#[tokio::test]
async fn counts_the_repository_ids_the_sequence_has_issued_not_the_rows() {
    let harness = Harness::new().await;
    let installation = installation(&harness).await;
    assert_eq!(recorded(&installation).await.highest_repository, 0);

    let ada = harness.caller("ada").await;
    let first = harness.repository(&ada, "acme").await.id;
    let second = harness.repository(&ada, "globex").await.id;
    assert_eq!(
        recorded(&installation).await.highest_repository,
        first.value().max(second.value())
    );

    // Raised with no repository under the new value.
    execute(
        &harness,
        "select setval(pg_get_serial_sequence('repositories', 'id'), 500)",
    )
    .await;
    assert_eq!(recorded(&installation).await.highest_repository, 500);
}

#[tokio::test]
async fn a_sequence_with_no_value_beside_repositories_is_an_error_not_none_issued() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    // The sequence reads as never drawn from, as it does to a role that may not read it.
    execute(
        &harness,
        "do $$ begin execute format('alter sequence %s restart', \
             pg_get_serial_sequence('repositories', 'id')); end $$",
    )
    .await;

    let mut check = installation(&harness).await.begin().await.unwrap();
    assert!(check.recorded().await.is_err());
}

#[tokio::test]
async fn records_the_stamp_proposed_and_settles_only_the_one_still_proposed() {
    let harness = Harness::new().await;
    let installation = installation(&harness).await;
    let mut check = installation.begin().await.unwrap();

    assert!(check.propose(None, Stamp(1)).await.unwrap());
    check.settle(Stamp(1)).await.unwrap();
    // Not over a proposal made since the value it was given was read.
    assert!(!check.propose(None, Stamp(9)).await.unwrap());
    assert!(!check.propose(Some(Stamp(9)), Stamp(9)).await.unwrap());
    assert!(
        check
            .propose(Some(Stamp(1)), Stamp(u128::MAX))
            .await
            .unwrap()
    );
    // Another stamp than the one proposed is not the mark's.
    check.settle(Stamp(7)).await.unwrap();
    let written = check.recorded().await.unwrap();
    assert_eq!(
        (written.stamp, written.next),
        (Some(Stamp(1)), Some(Stamp(u128::MAX)))
    );

    // Kept once written, though the check that wrote it ends.
    drop(check);
    let kept = recorded(&installation).await;
    assert_eq!(
        (kept.stamp, kept.next),
        (Some(Stamp(1)), Some(Stamp(u128::MAX)))
    );
}

#[tokio::test]
async fn skipping_repositories_numbers_the_next_past_the_value_and_never_lowers_it() {
    let harness = Harness::new().await;
    let installation = installation(&harness).await;
    let mut check = installation.begin().await.unwrap();

    check.skip_repositories(40).await.unwrap();
    assert_eq!(check.recorded().await.unwrap().highest_repository, 40);
    check.skip_repositories(12).await.unwrap();
    assert_eq!(check.recorded().await.unwrap().highest_repository, 40);
    drop(check);

    let ada = harness.caller("ada").await;
    assert_eq!(harness.repository(&ada, "acme").await.id.value(), 41);
}

#[tokio::test]
async fn one_check_holds_off_another_until_it_ends() {
    let harness = Harness::new().await;
    let installation = Arc::new(installation(&harness).await);
    let first = installation.begin().await.unwrap();

    let waiting = tokio::spawn({
        let installation = Arc::clone(&installation);
        async move { installation.begin().await.map(|_| ()) }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waiting.is_finished());

    drop(first);
    tokio::time::timeout(Duration::from_secs(30), waiting)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_copy_of_the_database_is_refused_once_the_other_has_checked() {
    let (production, copy) = (Harness::new().await, Harness::new().await);
    let objects = MemoryObjectStore::default();
    let ownership = |installation: PostgresInstallation| Ownership {
        installation: Arc::new(installation),
        marker: Arc::new(objects.marker()),
    };
    let checking = ownership(installation(&production).await);
    assert_eq!(checking.check().await, Ok(()));
    // The copy records what production recorded when it was copied.
    let copied = recorded(&installation(&production).await).await;
    let stamp = copied.stamp.unwrap();
    execute(
        &copy,
        &format!(
            "update installation set id = '{}', stamp = '{stamp}', next_stamp = '{stamp}'",
            copied.id
        ),
    )
    .await;
    let copying = ownership(installation(&copy).await);

    assert_eq!(copying.check().await, Ok(()));
    assert_eq!(checking.check().await, Err(NotOwned::Stamp));
    assert_eq!(checking.check().await, Err(NotOwned::Stamp));

    // Once the copy is stopped, production takes the store over, and the copy is refused.
    assert_eq!(checking.take_over().await, Ok(Claimed::TakenOver));
    assert_eq!(checking.check().await, Ok(()));
    assert_eq!(copying.check().await, Err(NotOwned::Stamp));
}
