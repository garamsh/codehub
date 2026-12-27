//! The contract of a landing and its record through the in-memory adapters.

pub mod common;

use common::Harness;
use test_support::contract::recorded_landing;

#[tokio::test]
async fn an_attempt_asked_again_leaves_what_was_recorded_since() {
    recorded_landing::an_attempt_asked_again_leaves_what_was_recorded_since::<Harness>().await;
}

#[tokio::test]
async fn an_attempt_is_its_principals_and_its_workspaces() {
    recorded_landing::an_attempt_is_its_principals_and_its_workspaces::<Harness>().await;
}

#[tokio::test]
async fn a_draft_that_changes_nothing_is_refused_unless_its_attempt_landed() {
    recorded_landing::a_draft_that_changes_nothing_is_refused_unless_its_attempt_landed::<Harness>(
    )
    .await;
}

#[tokio::test]
async fn a_permission_taken_away_before_the_move_refuses_the_landing() {
    recorded_landing::a_permission_taken_away_before_the_move_refuses_the_landing::<Harness>()
        .await;
}

#[tokio::test]
async fn an_outsides_answers_are_recorded_and_grow_old() {
    recorded_landing::an_outsides_answers_are_recorded_and_grow_old::<Harness>().await;
}

#[tokio::test]
async fn a_conflict_names_no_path_the_caller_may_not_read() {
    recorded_landing::a_conflict_names_no_path_the_caller_may_not_read::<Harness>().await;
}

#[tokio::test]
async fn a_landing_whose_answer_is_lost_lands_once() {
    recorded_landing::a_landing_whose_answer_is_lost_lands_once::<Harness>().await;
}

#[tokio::test]
async fn a_hold_that_ended_is_taken_again_once() {
    recorded_landing::a_hold_that_ended_is_taken_again_once::<Harness>().await;
}

#[tokio::test]
async fn a_version_records_how_it_was_made() {
    recorded_landing::a_version_records_how_it_was_made::<Harness>().await;
}
