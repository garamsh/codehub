//! The workspace of ADR 0048 through the in-memory adapters.

#[cfg(test)]
pub mod common;

use app::domain::ledger::changeset::Change;
use app::domain::store::file::{File, FileKind};
use app::port::driving::store::file_refusal::FileRefusal;
use app::port::driving::workspaces::source_control::{
    SourceControl, SourceControlError, WorkspaceError,
};
use common::Harness;
use test_support::contract::{Deployment, draft, workspace};

#[tokio::test]
async fn opening_a_workspace_again_answers_the_same_base() {
    workspace::opening_a_workspace_again_answers_the_same_base::<Harness>().await;
}

#[tokio::test]
async fn a_snapshot_of_an_add_a_modify_and_a_delete_answers_those_three_statuses() {
    workspace::a_snapshot_of_an_add_a_modify_and_a_delete_answers_those_three_statuses::<Harness>()
        .await;
}

#[tokio::test]
async fn a_snapshot_containing_a_path_the_caller_may_not_write_changes_nothing() {
    workspace::a_snapshot_containing_a_path_the_caller_may_not_write_changes_nothing::<Harness>()
        .await;
}

#[tokio::test]
async fn a_snapshot_with_content_that_was_not_uploaded_changes_nothing() {
    workspace::a_snapshot_with_content_that_was_not_uploaded_changes_nothing::<Harness>().await;
}

#[tokio::test]
async fn restoring_a_path_returns_it_to_its_base() {
    workspace::restoring_a_path_returns_it_to_its_base::<Harness>().await;
}

#[tokio::test]
async fn the_diff_shows_a_changed_line_and_marks_a_binary_path() {
    workspace::the_diff_shows_a_changed_line_and_marks_a_binary_path::<Harness>().await;
}

#[tokio::test]
async fn the_file_listing_returns_every_file_the_caller_may_read_and_omits_the_rest() {
    workspace::the_file_listing_returns_every_file_the_caller_may_read_and_omits_the_rest::<Harness>().await;
}

#[tokio::test]
async fn a_listing_fails_where_its_decision_cannot_be_made() {
    workspace::a_listing_fails_where_its_decision_cannot_be_made::<Harness>().await;
}

#[tokio::test]
async fn a_listing_of_many_paths_asks_the_decision_port_once() {
    workspace::a_listing_of_many_paths_asks_the_decision_port_once::<Harness>().await;
}

#[tokio::test]
async fn a_landing_without_a_message_lands_with_the_description() {
    workspace::a_landing_without_a_message_lands_with_the_description::<Harness>().await;
}

#[tokio::test]
async fn a_missing_workspace_is_not_found_by_every_operation_that_needs_one() {
    workspace::a_missing_workspace_is_not_found_by_every_operation_that_needs_one::<Harness>()
        .await;
}

#[tokio::test]
async fn a_workspace_is_opened_by_a_writer_and_read_by_a_reader_of_its_paths() {
    workspace::a_workspace_is_opened_by_a_writer_and_read_by_a_reader_of_its_paths::<Harness>()
        .await;
}

#[tokio::test]
async fn a_kind_change_is_marked_whatever_the_content_does() {
    workspace::a_kind_change_is_marked_whatever_the_content_does::<Harness>().await;
}

#[tokio::test]
async fn the_version_grows_on_snapshot_put_and_restore_and_not_on_describe() {
    workspace::the_version_grows_on_snapshot_put_and_restore_and_not_on_describe::<Harness>().await;
}

#[tokio::test]
async fn a_record_at_a_stale_version_is_refused_and_records_nothing() {
    workspace::a_record_at_a_stale_version_is_refused_and_records_nothing::<Harness>().await;
}

#[tokio::test]
async fn landing_closes_the_instance_and_reopening_starts_a_new_one_at_version_zero() {
    workspace::landing_closes_the_instance_and_reopening_starts_a_new_one_at_version_zero::<Harness>().await;
}

#[tokio::test]
async fn a_record_into_a_closed_instance_is_refused_though_the_version_matches() {
    workspace::a_record_into_a_closed_instance_is_refused_though_the_version_matches::<Harness>()
        .await;
}

#[tokio::test]
async fn a_record_between_the_landing_read_and_the_removal_is_kept() {
    workspace::a_record_between_the_landing_read_and_the_removal_is_kept::<Harness>().await;
}

#[tokio::test]
async fn a_removal_at_a_stale_version_or_instance_is_refused_and_keeps_the_draft() {
    workspace::a_removal_at_a_stale_version_or_instance_is_refused_and_keeps_the_draft::<Harness>()
        .await;
}

#[tokio::test]
async fn a_snapshot_takes_only_content_stored_as_the_chunking_rules_say() {
    workspace::a_snapshot_takes_only_content_stored_as_the_chunking_rules_say::<Harness>().await;
}

#[tokio::test]
async fn discarding_at_the_version_held_closes_the_instance() {
    workspace::discarding_at_the_version_held_closes_the_instance::<Harness>().await;
}

#[tokio::test]
async fn discarding_at_a_stale_version_is_answered_as_moved() {
    workspace::discarding_at_a_stale_version_is_answered_as_moved::<Harness>().await;
}

#[tokio::test]
async fn expiry_closes_a_workspace_once_it_has_been_idle() {
    workspace::expiry_closes_a_workspace_once_it_has_been_idle::<Harness>().await;
}

#[tokio::test]
async fn expiry_spares_a_workspace_recorded_into_during_the_sweep() {
    workspace::expiry_spares_a_workspace_recorded_into_during_the_sweep::<Harness>().await;
}

#[tokio::test]
async fn a_snapshot_applies_only_where_its_preconditions_hold_and_names_every_failed_path() {
    workspace::a_snapshot_applies_only_where_its_preconditions_hold_and_names_every_failed_path::<
        Harness,
    >()
    .await;
}

#[tokio::test]
async fn a_precondition_reads_a_path_the_draft_deletes_as_holding_nothing() {
    workspace::a_precondition_reads_a_path_the_draft_deletes_as_holding_nothing::<Harness>().await;
}

#[tokio::test]
async fn a_stage_with_a_precondition_is_recorded_only_where_it_holds() {
    workspace::a_stage_with_a_precondition_is_recorded_only_where_it_holds::<Harness>().await;
}

#[tokio::test]
async fn a_precondition_on_a_path_the_caller_may_not_read_is_refused_as_a_read() {
    workspace::a_precondition_on_a_path_the_caller_may_not_read_is_refused_as_a_read::<Harness>()
        .await;
}

#[tokio::test]
async fn a_precondition_is_checked_again_after_another_record_moves_the_draft() {
    workspace::a_precondition_is_checked_again_after_another_record_moves_the_draft::<Harness>()
        .await;
}

#[tokio::test]
async fn a_snapshot_takes_a_symlink_only_where_its_target_keeps_inside_the_repository() {
    workspace::a_snapshot_takes_a_symlink_only_where_its_target_keeps_inside_the_repository::<
        Harness,
    >()
    .await;
}

#[tokio::test]
async fn a_file_above_the_largest_source_control_was_given_is_refused() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let source_control = harness.source_control().with_max_file_size(4);
    let draft = draft("d");
    let stage = |content| {
        source_control.stage(
            &ada,
            repo.id,
            &draft,
            "f".parse().unwrap(),
            Change::File(File {
                kind: FileKind::Regular,
                chunked: false,
                content,
            }),
            Vec::new(),
        )
    };

    let five = repo.upload_for(&ada, &draft, "12345").await;
    assert_eq!(
        stage(five).await,
        Err(SourceControlError::Workspace(WorkspaceError::FileRefused(
            five,
            FileRefusal::TooLarge
        )))
    );
    // Control: a file of the largest size is taken.
    assert_eq!(
        stage(repo.upload_for(&ada, &draft, "1234").await).await,
        Ok(())
    );
}
