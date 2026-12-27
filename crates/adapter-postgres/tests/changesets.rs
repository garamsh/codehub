//! Browsing a repository's changesets through the PostgreSQL adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::changesets;

#[tokio::test]
async fn a_changeset_is_answered_with_its_parents_author_time_message_and_bot() {
    changesets::a_changeset_is_answered_with_its_parents_author_time_message_and_bot::<Harness>()
        .await;
}

#[tokio::test]
async fn a_history_page_follows_first_parents_from_main_and_goes_on_from_next() {
    changesets::a_history_page_follows_first_parents_from_main_and_goes_on_from_next::<Harness>()
        .await;
}

#[tokio::test]
async fn a_history_through_a_merge_follows_first_parents() {
    changesets::a_history_through_a_merge_follows_first_parents::<Harness>().await;
}

#[tokio::test]
async fn a_history_filtered_by_a_path_lists_the_changesets_that_change_at_or_under_it() {
    changesets::a_history_filtered_by_a_path_lists_the_changesets_that_change_at_or_under_it::<
        Harness,
    >()
    .await;
}

#[tokio::test]
async fn a_folder_lists_its_entries_with_the_changeset_that_last_changed_each() {
    changesets::a_folder_lists_its_entries_with_the_changeset_that_last_changed_each::<Harness>()
        .await;
}

#[tokio::test]
async fn a_partial_reader_learns_nothing_of_the_paths_it_may_not_read() {
    changesets::a_partial_reader_learns_nothing_of_the_paths_it_may_not_read::<Harness>().await;
}

#[tokio::test]
async fn a_first_changeset_differs_from_nothing() {
    changesets::a_first_changeset_differs_from_nothing::<Harness>().await;
}

#[tokio::test]
async fn a_changeset_differs_from_its_first_parent_or_the_base_given() {
    changesets::a_changeset_differs_from_its_first_parent_or_the_base_given::<Harness>().await;
}

#[tokio::test]
async fn a_merge_differs_from_its_first_parent() {
    changesets::a_merge_differs_from_its_first_parent::<Harness>().await;
}

#[tokio::test]
async fn binary_large_and_mode_changes_are_marked_and_not_counted() {
    changesets::binary_large_and_mode_changes_are_marked_and_not_counted::<Harness>().await;
}

#[tokio::test]
async fn a_difference_of_too_many_files_reads_no_content() {
    changesets::a_difference_of_too_many_files_reads_no_content::<Harness>().await;
}

#[tokio::test]
async fn a_difference_counts_only_the_files_the_caller_may_read() {
    changesets::a_difference_counts_only_the_files_the_caller_may_read::<Harness>().await;
}

#[tokio::test]
async fn a_difference_of_too_many_bytes_answers_only_its_counts() {
    changesets::a_difference_of_too_many_bytes_answers_only_its_counts::<Harness>().await;
}

#[tokio::test]
async fn a_folder_with_nothing_readable_under_it_is_not_shown() {
    changesets::a_folder_with_nothing_readable_under_it_is_not_shown::<Harness>().await;
}

#[tokio::test]
async fn a_changeset_that_changes_nothing_is_told_only_to_a_reader_of_the_whole_repository() {
    changesets::a_changeset_that_changes_nothing_is_told_only_to_a_reader_of_the_whole_repository::<Harness>().await;
}

#[tokio::test]
async fn a_changesets_checks_are_summarised_with_whether_it_was_reverted() {
    changesets::a_changesets_checks_are_summarised_with_whether_it_was_reverted::<Harness>().await;
}

#[tokio::test]
async fn a_summary_is_of_the_checks_the_reader_is_shown() {
    changesets::a_summary_is_of_the_checks_the_reader_is_shown::<Harness>().await;
}

#[tokio::test]
async fn the_log_reads_a_first_parent_chain_a_part_at_a_time() {
    changesets::the_log_reads_a_first_parent_chain_a_part_at_a_time::<Harness>().await;
}

#[tokio::test]
async fn a_file_is_read_as_of_the_changeset_named() {
    changesets::a_file_is_read_as_of_the_changeset_named::<Harness>().await;
}
