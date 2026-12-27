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

#[tokio::test]
async fn an_answer_is_as_old_as_its_question() {
    recorded_landing::an_answer_is_as_old_as_its_question::<Harness>().await;
}

#[tokio::test]
async fn many_paths_are_asked_about_side_by_side() {
    recorded_landing::many_paths_are_asked_about_side_by_side::<Harness>().await;
}

#[tokio::test]
async fn an_outside_too_slow_for_its_limit_refuses_within_one_round() {
    recorded_landing::an_outside_too_slow_for_its_limit_refuses_within_one_round::<Harness>().await;
}

#[tokio::test]
async fn an_attempt_nobody_can_judge_is_not_known() {
    recorded_landing::an_attempt_nobody_can_judge_is_not_known::<Harness>().await;
}

#[tokio::test]
async fn a_proposals_conflict_names_no_path_the_caller_may_not_read() {
    recorded_landing::a_proposals_conflict_names_no_path_the_caller_may_not_read::<Harness>().await;
}

#[tokio::test]
async fn an_answer_does_not_age_while_large_files_are_read() {
    recorded_landing::an_answer_does_not_age_while_large_files_are_read::<Harness>().await;
}

#[tokio::test]
async fn an_answer_past_half_its_limit_is_asked_for_again() {
    recorded_landing::an_answer_past_half_its_limit_is_asked_for_again::<Harness>().await;
}

#[tokio::test]
async fn one_slow_answer_ends_the_landing_at_the_limit() {
    recorded_landing::one_slow_answer_ends_the_landing_at_the_limit::<Harness>().await;
}
