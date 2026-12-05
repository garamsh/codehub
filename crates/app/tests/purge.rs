//! What a purge may claim, and what a claim ends, through the in-memory adapters.

use adapter_memory::MemoryRepositoryDirectory;
use app::domain::deletion::Deletion;
use app::domain::name::{OrganisationName, RepositoryName};
use app::domain::principal::Principal;
use app::domain::repository::RepositoryId;
use app::port::driven::directory_purge::{Condemned, DirectoryPurge, DueBefore};
use app::port::driven::repository_directory::RepositoryDirectory;

/// A time after every claim these tests make has lapsed or been recorded.
const LATER: i64 = i64::MAX / 2;
const LEASE: i64 = 300;
const NOW: i64 = 1_000;

#[cfg(test)]
fn names() -> (OrganisationName, RepositoryName) {
    ("acme".parse().unwrap(), "api".parse().unwrap())
}

#[cfg(test)]
async fn hidden_import() -> (MemoryRepositoryDirectory, RepositoryId) {
    let directory = MemoryRepositoryDirectory::default();
    let (organisation, repository) = names();
    directory.create_organisation(&organisation).await.unwrap();
    let id = directory
        .create_hidden_repository(&organisation, &repository)
        .await
        .unwrap();
    (directory, id)
}

#[tokio::test]
async fn an_import_still_making_progress_is_not_claimed() {
    let (directory, _) = hidden_import().await;
    let due = DueBefore {
        deletion: LATER,
        import_progress: 0,
    };

    let claimed = directory.purge().claim(due, NOW, LEASE).await.unwrap();

    assert_eq!(claimed, None);
}

#[tokio::test]
async fn claiming_an_abandoned_import_ends_it() {
    let (directory, id) = hidden_import().await;
    let (organisation, name) = names();
    let due = DueBefore {
        deletion: 0,
        import_progress: LATER,
    };

    let claimed = directory.purge().claim(due, NOW, LEASE).await.unwrap();

    assert_eq!(
        claimed,
        Some(Condemned::Repository {
            repository: id,
            organisation,
            name,
        })
    );
    assert!(directory.record_import_progress(id).await.is_err());
    assert!(directory.reveal_repository(id).await.is_err());
}

#[tokio::test]
async fn a_claimed_deletion_cannot_be_undeleted() {
    let directory = MemoryRepositoryDirectory::default();
    let (organisation, name) = names();
    directory.create_organisation(&organisation).await.unwrap();
    directory
        .create_repository(&organisation, &name)
        .await
        .unwrap();
    let deletion = Deletion {
        at: 0,
        by: Principal::new("https://issuer.example", "admin").unwrap(),
    };
    directory
        .delete_repository(&organisation, &name, &deletion)
        .await
        .unwrap();
    let due = DueBefore {
        deletion: 0,
        import_progress: 0,
    };

    directory.purge().claim(due, NOW, LEASE).await.unwrap();

    assert!(
        directory
            .undelete_repository(&organisation, &name)
            .await
            .is_err()
    );
}
