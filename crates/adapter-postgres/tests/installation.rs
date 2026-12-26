//! The installation against PostgreSQL: its own value, and the highest repository id its database
//! has issued (issue #468).

#[cfg(test)]
pub mod common;

use adapter_postgres::{Database, PostgresBackupSchedule, PostgresInstallation};
use app::port::driven::tenancy::backup_schedule::BackupSchedule;
use app::port::driven::tenancy::ownership::Installation;
use common::Harness;
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection};
use test_support::contract::Deployment;

#[cfg(test)]
async fn installation(harness: &Harness) -> PostgresInstallation {
    PostgresInstallation::new(&Database::connect(&harness.url(), 2).await.unwrap())
}

#[tokio::test]
async fn is_the_value_its_backups_record_and_each_database_has_its_own() {
    let (one, other) = (Harness::new().await, Harness::new().await);
    let recorded = PostgresBackupSchedule::new(&Database::connect(&one.url(), 2).await.unwrap())
        .installation()
        .await
        .unwrap();

    assert_eq!(installation(&one).await.id().await.unwrap(), recorded);
    assert_ne!(installation(&other).await.id().await.unwrap(), recorded);
}

#[tokio::test]
async fn counts_the_repository_ids_the_sequence_has_issued_not_the_rows() {
    let harness = Harness::new().await;
    let installation = installation(&harness).await;
    assert_eq!(installation.highest_repository().await.unwrap(), 0);

    let ada = harness.caller("ada").await;
    let first = harness.repository(&ada, "acme").await.id;
    let second = harness.repository(&ada, "globex").await.id;
    assert_eq!(
        installation.highest_repository().await.unwrap(),
        first.value().max(second.value())
    );

    // Raised as a restore's steps raise it, with no repository under the new value.
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    connection
        .execute(AssertSqlSafe(
            "select setval(pg_get_serial_sequence('repositories', 'id'), 500)".to_owned(),
        ))
        .await
        .unwrap();
    assert_eq!(installation.highest_repository().await.unwrap(), 500);
}
