//! What a caller who may read part of a repository is shown of its checks, through the PostgreSQL
//! adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::partial_reader;

#[tokio::test]
async fn a_partial_reader_sees_the_checks_it_may_read_and_their_output_within_their_scope() {
    partial_reader::a_partial_reader_sees_the_checks_it_may_read_and_their_output_within_their_scope::<Harness>().await;
}

#[tokio::test]
async fn unreadable_definitions_are_shown_to_who_may_read_their_folder() {
    partial_reader::unreadable_definitions_are_shown_to_who_may_read_their_folder::<Harness>()
        .await;
}

#[tokio::test]
async fn a_partial_readers_plan_names_only_what_it_may_read() {
    partial_reader::a_partial_readers_plan_names_only_what_it_may_read::<Harness>().await;
}

#[tokio::test]
async fn a_partial_reader_is_shown_only_the_conflicting_paths_it_may_read() {
    partial_reader::a_partial_reader_is_shown_only_the_conflicting_paths_it_may_read::<Harness>()
        .await;
}

#[tokio::test]
async fn a_landing_that_adds_a_check_reading_beyond_its_author_is_refused() {
    partial_reader::a_landing_that_adds_a_check_reading_beyond_its_author_is_refused::<Harness>()
        .await;
}

#[tokio::test]
async fn a_landing_is_judged_by_the_tree_it_lands() {
    partial_reader::a_landing_is_judged_by_the_tree_it_lands::<Harness>().await;
}

#[tokio::test]
async fn a_landing_refused_for_what_a_need_reads_names_nothing() {
    partial_reader::a_landing_refused_for_what_a_need_reads_names_nothing::<Harness>().await;
}

#[tokio::test]
async fn a_landing_that_changes_a_needed_check_asks_nothing_of_who_needs_it() {
    partial_reader::a_landing_that_changes_a_needed_check_asks_nothing_of_who_needs_it::<Harness>()
        .await;
}

#[tokio::test]
async fn a_check_file_that_cannot_be_parsed_leaves_the_other_files_judged() {
    partial_reader::a_check_file_that_cannot_be_parsed_leaves_the_other_files_judged::<Harness>()
        .await;
}

#[tokio::test]
async fn a_revert_that_would_define_a_check_no_landing_judged_conflicts() {
    partial_reader::a_revert_that_would_define_a_check_no_landing_judged_conflicts::<Harness>()
        .await;
}

#[tokio::test]
async fn a_revert_that_would_widen_a_later_checks_scope_through_its_needs_conflicts() {
    partial_reader::a_revert_that_would_widen_a_later_checks_scope_through_its_needs_conflicts::<
        Harness,
    >()
    .await;
}

#[tokio::test]
async fn a_partial_readers_proposals_count_only_what_it_may_read() {
    partial_reader::a_partial_readers_proposals_count_only_what_it_may_read::<Harness>().await;
}

#[tokio::test]
async fn a_partial_readers_proposal_plan_says_nothing_of_what_it_may_not_read() {
    partial_reader::a_partial_readers_proposal_plan_says_nothing_of_what_it_may_not_read::<Harness>()
        .await;
}

#[tokio::test]
async fn a_plans_conflict_names_no_path_its_maker_may_not_read() {
    partial_reader::a_plans_conflict_names_no_path_its_maker_may_not_read::<Harness>().await;
}

#[tokio::test]
async fn a_hidden_file_changes_no_conflict_a_partial_reader_is_told() {
    partial_reader::a_hidden_file_changes_no_conflict_a_partial_reader_is_told::<Harness>().await;
}

#[tokio::test]
async fn conflicts_are_not_worked_out_past_the_most_files() {
    partial_reader::conflicts_are_not_worked_out_past_the_most_files::<Harness>().await;
}

#[tokio::test]
async fn reading_a_proposal_that_merges_stores_nothing() {
    partial_reader::reading_a_proposal_that_merges_stores_nothing::<Harness>().await;
}
