//! The check follower (ADR 0118) over the in-memory adapters.

#[cfg(test)]
pub mod common;

use std::sync::Arc;

use app::domain::store::address::Address;
use app::port::driven::checks::check_definitions::{CheckDefinitions, CheckFileError};
use app::port::driven::checks::owed_checks::{OwedCheck, OwedChecks};
use app::port::driven::store::collection_marks::CollectionMarks;
use app::port::driven::store::object_store::ObjectStore;
use app::use_case::assembly::check_follower;
use app::use_case::checks::check_follower::Pass;
use app::use_case::checks::post_land_checks::PostLandChecksAdapters;
use app::use_case::ledger::landing_attempts::LandingAttempts;
use common::Harness;
use test_support::contract::runner_deployment::RunnerDeployment;
use test_support::contract::{At, Deployment, draft, follower, statements};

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

/// The follower is given the store as it is, as the `worker` gives it, and what its reverts merge
/// is kept: a file a sweep is deleting is not merged into `main`.
#[tokio::test]
async fn a_revert_that_merges_a_file_into_one_a_sweep_has_claimed_is_refused() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let landed = async |name: &str, files: &[(&str, &str)]| {
        let name = draft(name);
        repo.stage(&ada, &name, files).await;
        repo.land(&ada, &name, "plain").await.unwrap()
    };
    let broken = "not a check file";
    harness.teach(
        broken,
        Err(CheckFileError::Syntax {
            line: 1,
            description: broken.to_owned(),
        }),
    );
    let file = harness.definitions().file().to_string();
    let base = landed("base", &[("a", "1\n2\n3\n4\n5\n6\n7\n8\n")]).await;
    let bad = landed("bad", &[(&file, broken), ("a", "x\n2\n3\n4\n5\n6\n7\n8\n")]).await;
    let last = landed("last", &[("a", "x\n2\n3\n4\n5\n6\n7\ny\n")]).await;
    let owed = OwedCheck {
        repository: repo.id,
        changeset: base,
    };
    harness.owed().delete(owed).await.unwrap();
    let merged = Address::of(b"1\n2\n3\n4\n5\n6\n7\ny\n");
    harness.marks().mark(repo.id, &[merged], 0).await.unwrap();
    let claimed = harness.marks().claim(repo.id, &[merged]).await.unwrap();
    assert_eq!(claimed, [merged]);
    let follower = check_follower(
        PostLandChecksAdapters {
            objects: harness.objects().clone(),
            ..harness.assembly().post_land_checks_adapters()
        },
        harness.marks().clone(),
        LandingAttempts::default(),
        Arc::new(At(0)),
    );

    assert_eq!(follower.pass().await, Pass::Failed);

    assert_eq!(repo.main().await, Some(last), "{bad} was reverted");
    let stored = harness.objects().exists(repo.id, merged).await.unwrap();
    assert!(!stored);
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
