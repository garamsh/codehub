//! The purge's claim and removal against PostgreSQL.

#[cfg(test)]
pub mod common;

use adapter_postgres::{Database, PostgresDirectoryPurge};
use app::domain::name::{OrganisationName, RepositoryName};
use app::domain::repository::RepositoryId;
use app::port::driven::directory_purge::{Condemned, DirectoryPurge, DueBefore};
use app::port::driven::repository_directory::RepositoryDirectory;
use common::Harness;

const LATER: i64 = i64::MAX / 2;
const LEASE: i64 = 300;
const NOW: i64 = 1_000;

#[cfg(test)]
async fn hidden_import(harness: &Harness) -> (OrganisationName, RepositoryName, RepositoryId) {
    let organisation: OrganisationName = "acme".parse().unwrap();
    let name: RepositoryName = "api".parse().unwrap();
    harness
        .directory
        .create_organisation(&organisation)
        .await
        .unwrap();
    let id = harness
        .directory
        .create_hidden_repository(&organisation, &name)
        .await
        .unwrap();
    (organisation, name, id)
}

#[cfg(test)]
async fn purge(harness: &Harness) -> PostgresDirectoryPurge {
    PostgresDirectoryPurge::new(&Database::connect(&harness.url(), 2).await.unwrap())
}

#[tokio::test]
async fn only_an_abandoned_import_is_claimed_and_the_claim_ends_it() {
    let harness = Harness::new().await;
    let (organisation, name, id) = hidden_import(&harness).await;
    let purge = purge(&harness).await;
    let fresh = DueBefore {
        deletion: 0,
        import_progress: 0,
    };
    let abandoned = DueBefore {
        deletion: 0,
        import_progress: LATER,
    };

    assert_eq!(purge.claim(fresh, NOW, LEASE).await.unwrap(), None);
    let claimed = purge.claim(abandoned, NOW, LEASE).await.unwrap();

    assert_eq!(
        claimed,
        Some(Condemned::Repository {
            repository: id,
            organisation,
            name,
        })
    );
    assert!(harness.directory.record_import_progress(id).await.is_err());
    assert!(harness.directory.reveal_repository(id).await.is_err());
}

#[tokio::test]
async fn removing_a_claimed_import_frees_its_name() {
    let harness = Harness::new().await;
    let (organisation, name, id) = hidden_import(&harness).await;
    let purge = purge(&harness).await;
    let abandoned = DueBefore {
        deletion: 0,
        import_progress: LATER,
    };
    purge.claim(abandoned, NOW, LEASE).await.unwrap();

    while purge.remove_rows(id).await.unwrap() > 0 {}
    purge.remove_repository(id).await.unwrap();

    harness
        .directory
        .create_hidden_repository(&organisation, &name)
        .await
        .unwrap();
}
