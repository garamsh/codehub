//! What the repository directory answers from the database.

#[cfg(test)]
pub mod common;

use app::domain::name::{OrganisationName, RepositoryName};
use app::domain::repository::RepositoryId;
use app::port::driven::repository_directory::{DirectoryError, RepositoryDirectory};
use common::Harness;
use test_support::contract::Deployment;

#[tokio::test]
async fn answers_the_names_of_a_repository_from_its_identifier() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    let id = harness.repository(&ada, "acme").await.id;
    let acme: OrganisationName = "acme".parse().unwrap();
    let app: RepositoryName = "app".parse().unwrap();

    assert_eq!(harness.directory.names_of(id).await, Ok(Some((acme, app))));
    // An identifier nothing was assigned, and one beyond the stored range, name nothing.
    assert_eq!(
        harness
            .directory
            .names_of(RepositoryId::new(id.value() + 1))
            .await,
        Ok(None)
    );
    assert_eq!(
        harness
            .directory
            .names_of(RepositoryId::new(u64::MAX))
            .await,
        Ok(None)
    );
}

#[tokio::test]
async fn finds_a_hidden_repository_only_once_revealed_and_holds_its_name_meanwhile() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    let acme: OrganisationName = "acme".parse().unwrap();
    let copy: RepositoryName = "copy".parse().unwrap();

    let id = harness
        .directory
        .create_hidden_repository(&acme, &copy)
        .await
        .unwrap();
    assert_eq!(
        harness.directory.find_repository(&acme, &copy).await,
        Err(DirectoryError::RepositoryNotFound(
            acme.clone(),
            copy.clone()
        ))
    );
    assert_eq!(
        harness.directory.create_repository(&acme, &copy).await,
        Err(DirectoryError::RepositoryExists(acme.clone(), copy.clone()))
    );

    harness.directory.reveal_repository(id).await.unwrap();
    assert_eq!(
        harness.directory.find_repository(&acme, &copy).await,
        Ok(id)
    );
}
