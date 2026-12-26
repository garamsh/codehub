//! The party acting for a principal, through the PostgreSQL adapters, and the actor columns of a
//! deletion, which only this store keeps (ADR 0101).

#[cfg(test)]
pub mod common;

use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::organisation::repository::RepositoryId;
use app::port::driving::organisation::repositories::Repositories;
use common::Harness;
use sqlx::{Connection, PgConnection};
use test_support::contract::{Deployment, actors};

#[tokio::test]
async fn a_bots_call_is_its_owners_principal_with_the_bot_beside_it() {
    actors::a_bots_call_is_its_owners_principal_with_the_bot_beside_it::<Harness>().await;
}

#[tokio::test]
async fn a_workspace_a_bot_opens_records_the_bot() {
    actors::a_workspace_a_bot_opens_records_the_bot::<Harness>().await;
}

#[tokio::test]
async fn a_run_a_bot_starts_records_the_bot() {
    actors::a_run_a_bot_starts_records_the_bot::<Harness>().await;
}

#[tokio::test]
async fn a_changeset_a_bot_lands_names_the_bot_in_its_author() {
    actors::a_changeset_a_bot_lands_names_the_bot_in_its_author::<Harness>().await;
}

#[tokio::test]
async fn a_changeset_a_bot_proposes_names_the_bot_in_its_author() {
    actors::a_changeset_a_bot_proposes_names_the_bot_in_its_author::<Harness>().await;
}

/// Who deleted the row and the actor beside it, as a tombstone stores them.
#[cfg(test)]
type Tombstone = (Option<String>, Option<String>, Option<String>);

/// The tombstone of the repository `id`.
#[cfg(test)]
async fn repository_tombstone(connection: &mut PgConnection, id: RepositoryId) -> Tombstone {
    sqlx::query_as(
        "select deleted_by::text, deleted_by_actor_issuer, deleted_by_actor_subject \
         from repositories where id = $1",
    )
    .bind(i64::try_from(id.value()).unwrap())
    .fetch_one(connection)
    .await
    .unwrap()
}

/// The tombstone of the organisation `name`.
#[cfg(test)]
async fn organisation_tombstone(connection: &mut PgConnection, name: &str) -> Tombstone {
    sqlx::query_as(
        "select deleted_by::text, deleted_by_actor_issuer, deleted_by_actor_subject \
         from organisations where name = $1",
    )
    .bind(name)
    .fetch_one(connection)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_deletion_a_bot_makes_stores_the_bot_beside_the_principal() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    let bot = harness.bot("ada", actors::BOT).await;
    let repo = harness.repository(&ada, "acme").await;
    let (acme, app) = (organisation("acme"), repository("app"));
    let ada_id = Some(ada.principal().id().to_string());
    let by_bot = (
        ada_id.clone(),
        Some("https://id.test".to_owned()),
        Some(actors::BOT.to_owned()),
    );
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    let repositories = harness.repositories();

    repositories
        .delete_repository(&bot, &acme, &app, 1_000)
        .await
        .unwrap();
    assert_eq!(repository_tombstone(&mut connection, repo.id).await, by_bot);
    repositories
        .undelete_repository(&ada, &acme, &app)
        .await
        .unwrap();
    assert_eq!(
        repository_tombstone(&mut connection, repo.id).await,
        (None, None, None)
    );

    // The control: the owner's own deletion stores no actor.
    repositories
        .delete_repository(&ada, &acme, &app, 2_000)
        .await
        .unwrap();
    assert_eq!(
        repository_tombstone(&mut connection, repo.id).await,
        (ada_id.clone(), None, None)
    );
    repositories
        .undelete_repository(&ada, &acme, &app)
        .await
        .unwrap();

    // An organisation's deletion stores the bot on it and on the repositories deleted with it.
    repositories
        .delete_organisation(&bot, &acme, 3_000)
        .await
        .unwrap();
    assert_eq!(
        organisation_tombstone(&mut connection, "acme").await,
        by_bot
    );
    assert_eq!(repository_tombstone(&mut connection, repo.id).await, by_bot);
}

#[tokio::test]
async fn the_previous_versions_deletion_and_undeletion_leave_no_actor_behind() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    let bot = harness.bot("ada", actors::BOT).await;
    let repo = harness.repository(&ada, "acme").await;
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    harness
        .repositories()
        .delete_repository(&bot, &organisation("acme"), &repository("app"), 1_000)
        .await
        .unwrap();
    assert_eq!(
        repository_tombstone(&mut connection, repo.id).await.2,
        Some(actors::BOT.to_owned())
    );

    // The previous version undeletes and deletes without the actor columns.
    sqlx::query(
        "update repositories set deleted_at = null, deleted_by = null, \
         deleted_with_organisation = false where id = $1",
    )
    .bind(i64::try_from(repo.id.value()).unwrap())
    .execute(&mut connection)
    .await
    .unwrap();
    assert_eq!(
        repository_tombstone(&mut connection, repo.id).await,
        (None, None, None)
    );
    sqlx::query("update repositories set deleted_at = 2000, deleted_by = $2::uuid where id = $1")
        .bind(i64::try_from(repo.id.value()).unwrap())
        .bind(ada.principal().id().to_string())
        .execute(&mut connection)
        .await
        .unwrap();
    assert_eq!(
        repository_tombstone(&mut connection, repo.id).await,
        (Some(ada.principal().id().to_string()), None, None)
    );
}

#[cfg(test)]
fn organisation(name: &str) -> OrganisationName {
    name.parse().unwrap()
}

#[cfg(test)]
fn repository(name: &str) -> RepositoryName {
    name.parse().unwrap()
}
