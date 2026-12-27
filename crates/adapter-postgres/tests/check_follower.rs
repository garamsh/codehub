//! The check follower (ADR 0118) over the PostgreSQL adapters.

#[cfg(test)]
pub mod common;

use app::port::driven::checks::owed_checks::{OwedCheck, OwedChecks};
use common::Harness;
use sqlx::{Connection, PgConnection};
use test_support::contract::{Deployment, draft};
use test_support::contract::{follower, statements};

#[tokio::test]
async fn a_follower_stopped_for_100_landings_plans_each_once() {
    follower::a_follower_stopped_for_100_landings_plans_each_once::<Harness>().await;
}

#[tokio::test]
async fn a_changeset_that_cannot_be_planned_is_tried_again_and_nothing_is_passed_over() {
    follower::a_changeset_that_cannot_be_planned_is_tried_again_and_nothing_is_passed_over::<Harness>().await;
}

#[tokio::test]
async fn a_landing_succeeds_with_every_checks_adapter_failing() {
    follower::a_landing_succeeds_with_every_checks_adapter_failing::<Harness>().await;
}

#[tokio::test]
async fn each_changeset_is_planned_once_beside_a_server_of_the_previous_version() {
    follower::each_changeset_is_planned_once_beside_a_server_of_the_previous_version::<Harness>()
        .await;
}

#[tokio::test]
async fn a_repository_with_no_position_that_owes_nothing_is_planned_at_its_head() {
    follower::a_repository_with_no_position_that_owes_nothing_is_planned_at_its_head::<Harness>()
        .await;
}

#[tokio::test]
async fn a_changeset_is_planned_once_the_position_has_passed_it() {
    follower::a_changeset_is_planned_once_the_position_has_passed_it::<Harness>().await;
}

#[tokio::test]
async fn a_position_that_is_not_on_main_plans_its_head_alone() {
    follower::a_position_that_is_not_on_main_plans_its_head_alone::<Harness>().await;
}

#[tokio::test]
async fn a_repository_is_claimed_by_one_until_the_claim_lapses() {
    follower::a_repository_is_claimed_by_one_until_the_claim_lapses::<Harness>().await;
}

#[tokio::test]
async fn a_conclusion_stated_twice_is_one_statement() {
    statements::a_conclusion_stated_twice_is_one_statement::<Harness>().await;
}

#[tokio::test]
async fn unreadable_definitions_are_stated_as_could_not_run() {
    statements::unreadable_definitions_are_stated_as_could_not_run::<Harness>().await;
}

#[tokio::test]
async fn a_check_named_checks_file_is_stated_as_any_check() {
    statements::a_check_named_checks_file_is_stated_as_any_check::<Harness>().await;
}

#[tokio::test]
async fn nothing_is_stated_of_a_changeset_that_arrived_without_a_record() {
    statements::nothing_is_stated_of_a_changeset_that_arrived_without_a_record::<Harness>().await;
}

#[tokio::test]
async fn a_signalled_command_failed_and_one_never_started_could_not_run() {
    statements::a_signalled_command_failed_and_one_never_started_could_not_run::<Harness>().await;
}

/// The migration gives a repository that owes nothing its `main` as its position, and one that
/// owes checks none, so that the follower begins at what it owes.
#[tokio::test]
async fn the_migration_positions_the_repositories_that_owe_nothing_at_their_main() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    let owes = harness.repository(&ada, "owes").await;
    let settled = harness.repository(&ada, "settled").await;
    let mut heads = Vec::new();
    for repo in [&owes, &settled] {
        let name = draft("work");
        repo.stage(&ada, &name, &[("a", "1\n")]).await;
        heads.push(repo.land(&ada, &name, "work").await.unwrap());
    }
    let paid = OwedCheck {
        repository: settled.id,
        changeset: heads[1],
    };
    harness.owed.delete(paid).await.unwrap();
    let migration = include_str!("../migrations/0057_check_positions.sql");
    let seeding = migration
        .split(';')
        .find(|statement| statement.contains("insert into check_positions"))
        .unwrap();
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();

    sqlx::raw_sql(seeding)
        .execute(&mut connection)
        .await
        .unwrap();

    let positions: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("select repository, planned from check_positions")
            .fetch_all(&mut connection)
            .await
            .unwrap();
    let settled = i64::try_from(settled.id.value()).unwrap();
    assert_eq!(positions, [(settled, heads[1].digest().to_vec())]);
}
