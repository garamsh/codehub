//! The backup schedule against PostgreSQL: which repository's layout is due, where it stands, and
//! the lease that keeps two workers off one layout.

#[cfg(test)]
pub mod common;

use adapter_postgres::{Database, PostgresBackupSchedule};
use app::domain::organisation::deletion::Deletion;
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::organisation::backup_schedule::{BackupSchedule, Standing};
use app::port::driven::organisation::repository_directory::RepositoryDirectory;
use common::Harness;
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection};
use test_support::contract::Deployment;

const LEASE: i64 = 900;
const NOW: i64 = 1_000;
const DAY: i64 = 86_400;

#[cfg(test)]
async fn schedule(harness: &Harness) -> PostgresBackupSchedule {
    PostgresBackupSchedule::new(&Database::connect(&harness.url(), 2).await.unwrap())
}

#[cfg(test)]
async fn run(harness: &Harness, statement: &str) {
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    connection
        .execute(AssertSqlSafe(statement.to_owned()))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_visible_repository_is_due_at_once_and_held_until_its_lease_lapses() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    let id = harness.repository(&ada, "acme").await.id;
    let acme: OrganisationName = "acme".parse().unwrap();
    let copy: RepositoryName = "copy".parse().unwrap();
    harness
        .directory
        .create_hidden_repository(&acme, &copy)
        .await
        .unwrap();
    let schedule = schedule(&harness).await;

    let claim = schedule.claim(NOW, LEASE).await.unwrap().unwrap();
    assert_eq!((claim.repository, claim.standing), (id, Standing::Live));
    assert_eq!(schedule.claim(NOW, LEASE).await.unwrap(), None);
    assert!(schedule.renew(&claim, NOW + 1, LEASE).await.unwrap());

    let taken = schedule
        .claim(NOW + 1 + LEASE, LEASE)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(taken.repository, id);
    assert_ne!(taken.token, claim.token);
    assert!(
        !schedule
            .renew(&claim, NOW + 1 + LEASE, LEASE)
            .await
            .unwrap()
    );
    schedule.finish(&claim, NOW).await.unwrap();
    assert_eq!(schedule.claim(NOW + 1 + LEASE, LEASE).await.unwrap(), None);
}

#[tokio::test]
async fn a_finished_layout_is_due_again_at_the_time_it_was_given() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    let id = harness.repository(&ada, "acme").await.id;
    let schedule = schedule(&harness).await;

    let claim = schedule.claim(NOW, LEASE).await.unwrap().unwrap();
    schedule.finish(&claim, NOW + DAY).await.unwrap();

    assert_eq!(schedule.claim(NOW + DAY - 1, LEASE).await.unwrap(), None);
    let again = schedule.claim(NOW + DAY, LEASE).await.unwrap().unwrap();
    assert_eq!(again.repository, id);
}

#[tokio::test]
async fn two_workers_never_hold_one_layout() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    let (first, second) = (schedule(&harness).await, schedule(&harness).await);

    let (one, other) = tokio::join!(first.claim(NOW, LEASE), second.claim(NOW, LEASE));

    assert_eq!(
        [one.unwrap(), other.unwrap()]
            .iter()
            .filter(|claim| claim.is_some())
            .count(),
        1
    );
}

#[tokio::test]
async fn a_deleted_repository_is_pruned_and_a_purged_one_forgotten() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    let id = harness.repository(&ada, "acme").await.id;
    let acme: OrganisationName = "acme".parse().unwrap();
    let app: RepositoryName = "app".parse().unwrap();
    let schedule = schedule(&harness).await;
    let first = schedule.claim(NOW, LEASE).await.unwrap().unwrap();
    schedule.finish(&first, NOW).await.unwrap();
    harness
        .directory
        .delete_repository(
            &acme,
            &app,
            &Deletion {
                at: NOW,
                by: ada.principal().id(),
                actor: None,
            },
        )
        .await
        .unwrap();

    let deleted = schedule.claim(NOW, LEASE).await.unwrap().unwrap();
    assert_eq!(deleted.standing, Standing::Deleted);
    schedule.forget(&deleted).await.unwrap();
    schedule.finish(&deleted, NOW).await.unwrap();

    // A layout whose repository is purged: its row in the directory is gone.
    let purged = RepositoryId::new(id.value() + 100);
    run(
        &harness,
        &format!(
            "insert into repository_backups (repository_id, due_at) values ({}, 0)",
            purged.value()
        ),
    )
    .await;
    let gone = schedule.claim(NOW, LEASE).await.unwrap().unwrap();
    assert_eq!((gone.repository, gone.standing), (purged, Standing::Gone));
    schedule.forget(&gone).await.unwrap();
    schedule.finish(&gone, 0).await.unwrap();

    let left = schedule.claim(NOW, LEASE).await.unwrap().unwrap();
    assert_eq!(left.repository, id);
    schedule.finish(&left, NOW + DAY).await.unwrap();
    assert_eq!(schedule.claim(NOW, LEASE).await.unwrap(), None);
}

#[tokio::test]
async fn an_operator_claims_a_layout_not_yet_due_unless_it_is_held() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    let id = harness.repository(&ada, "acme").await.id;
    let schedule = schedule(&harness).await;
    let swept = schedule.claim(NOW, LEASE).await.unwrap().unwrap();

    assert_eq!(
        schedule.claim_repository(id, NOW, LEASE).await.unwrap(),
        None
    );
    schedule.finish(&swept, NOW + DAY).await.unwrap();

    let claimed = schedule
        .claim_repository(id, NOW, LEASE)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((claimed.repository, claimed.standing), (id, Standing::Live));
    assert_eq!(
        schedule
            .claim_repository(RepositoryId::new(id.value() + 1), NOW, LEASE)
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn the_collection_schedule_keeps_its_own_due_times() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    let id = harness.repository(&ada, "acme").await.id;
    let database = Database::connect(&harness.url(), 2).await.unwrap();
    let (backups, collections) = (
        PostgresBackupSchedule::new(&database),
        PostgresBackupSchedule::collections(&database),
    );

    let backup = backups.claim(NOW, LEASE).await.unwrap().unwrap();
    backups.finish(&backup, NOW + DAY).await.unwrap();
    let collection = collections.claim(NOW, LEASE).await.unwrap().unwrap();
    assert_eq!(
        (collection.repository, collection.standing),
        (id, Standing::Live)
    );
    collections
        .finish(&collection, NOW + 2 * DAY)
        .await
        .unwrap();

    assert_eq!(collections.claim(NOW + DAY, LEASE).await.unwrap(), None);
    assert_eq!(
        backups
            .claim(NOW + DAY, LEASE)
            .await
            .unwrap()
            .unwrap()
            .repository,
        id
    );
    assert_eq!(
        collections
            .claim(NOW + 2 * DAY, LEASE)
            .await
            .unwrap()
            .unwrap()
            .repository,
        id
    );
}

#[tokio::test]
async fn each_database_keeps_one_installation_value_of_its_own() {
    let (one, other) = (Harness::new().await, Harness::new().await);

    let kept = schedule(&one).await.installation().await.unwrap();

    assert!(!kept.is_empty());
    assert_eq!(schedule(&one).await.installation().await.unwrap(), kept);
    assert_ne!(schedule(&other).await.installation().await.unwrap(), kept);
}
