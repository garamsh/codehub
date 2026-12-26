//! Runs started in a workspace, through the PostgreSQL adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::runs;

#[tokio::test]
async fn starting_a_run_needs_the_run_action() {
    runs::starting_a_run_needs_the_run_action::<Harness>().await;
}

#[tokio::test]
async fn an_add_path_outside_the_prefix_is_refused() {
    runs::an_add_path_outside_the_prefix_is_refused::<Harness>().await;
}

#[tokio::test]
async fn every_path_sent_and_the_settings_file_must_be_readable() {
    runs::every_path_sent_and_the_settings_file_must_be_readable::<Harness>().await;
}

#[tokio::test]
async fn a_settings_file_that_does_not_parse_is_refused() {
    runs::a_settings_file_that_does_not_parse_is_refused::<Harness>().await;
}

#[tokio::test]
async fn seeding_a_cache_needs_read_on_the_whole_repository() {
    runs::seeding_a_cache_needs_read_on_the_whole_repository::<Harness>().await;
}

#[tokio::test]
async fn a_cache_built_from_a_deleted_folder_seeds_no_run_of_one_who_may_not_read_it() {
    runs::a_cache_built_from_a_deleted_folder_seeds_no_run_of_one_who_may_not_read_it::<Harness>()
        .await;
}

#[tokio::test]
async fn a_run_under_an_outside_decision_point_starts_with_no_seed() {
    runs::a_run_under_an_outside_decision_point_starts_with_no_seed::<Harness>().await;
}

#[tokio::test]
async fn a_run_seeds_from_the_root_check_at_the_latest_landing_then_the_smallest_name() {
    runs::a_run_seeds_from_the_root_check_at_the_latest_landing_then_the_smallest_name::<Harness>()
        .await;
}

#[tokio::test]
async fn a_cache_main_has_no_ref_for_starts_empty_without_a_read_check() {
    runs::a_cache_main_has_no_ref_for_starts_empty_without_a_read_check::<Harness>().await;
}

#[tokio::test]
async fn another_principals_run_is_not_found() {
    runs::another_principals_run_is_not_found::<Harness>().await;
}

#[tokio::test]
async fn cancelling_ends_a_run_and_the_latest_is_the_latest_ended() {
    runs::cancelling_ends_a_run_and_the_latest_is_the_latest_ended::<Harness>().await;
}

#[tokio::test]
async fn a_bots_run_writes_back_only_where_its_scope_names_write() {
    runs::a_bots_run_writes_back_only_where_its_scope_names_write::<Harness>().await;
}

#[tokio::test]
async fn a_bot_cancels_a_run_only_where_its_scope_names_run() {
    runs::a_bot_cancels_a_run_only_where_its_scope_names_run::<Harness>().await;
}

#[tokio::test]
async fn an_exited_run_writes_its_changes_to_the_workspace() {
    runs::an_exited_run_writes_its_changes_to_the_workspace::<Harness>().await;
}

#[tokio::test]
async fn a_run_that_changed_nothing_is_written_though_the_workspace_moved() {
    runs::a_run_that_changed_nothing_is_written_though_the_workspace_moved::<Harness>().await;
}

#[tokio::test]
async fn a_moved_workspace_takes_no_write_and_the_paths_are_named() {
    runs::a_moved_workspace_takes_no_write_and_the_paths_are_named::<Harness>().await;
}

#[tokio::test]
async fn a_denied_write_writes_nothing_and_names_the_paths() {
    runs::a_denied_write_writes_nothing_and_names_the_paths::<Harness>().await;
}

#[tokio::test]
async fn a_run_that_did_not_exit_writes_nothing() {
    runs::a_run_that_did_not_exit_writes_nothing::<Harness>().await;
}

#[tokio::test]
async fn a_report_naming_a_missing_object_ends_as_executor_failed() {
    runs::a_report_naming_a_missing_object_ends_as_executor_failed::<Harness>().await;
}

#[tokio::test]
async fn a_run_of_a_closed_instance_writes_nothing_and_moves_no_ref() {
    runs::a_run_of_a_closed_instance_writes_nothing_and_moves_no_ref::<Harness>().await;
}

#[tokio::test]
async fn cache_refs_move_by_compare_and_swap_and_a_landing_removes_them() {
    runs::cache_refs_move_by_compare_and_swap_and_a_landing_removes_them::<Harness>().await;
}

#[tokio::test]
async fn a_run_lists_its_output_tree_under_a_prefix() {
    runs::a_run_lists_its_output_tree_under_a_prefix::<Harness>().await;
}

#[tokio::test]
async fn a_run_gives_download_grants_for_the_streams_it_reported() {
    runs::a_run_gives_download_grants_for_the_streams_it_reported::<Harness>().await;
}

#[tokio::test]
async fn a_report_of_the_other_kind_is_refused() {
    runs::a_report_of_the_other_kind_is_refused::<Harness>().await;
}

#[tokio::test]
async fn a_run_whose_lease_lapses_is_offered_again_and_one_past_its_deadline_times_out() {
    runs::a_run_whose_lease_lapses_is_offered_again_and_one_past_its_deadline_times_out::<Harness>(
    )
    .await;
}

#[tokio::test]
async fn a_run_being_reported_cannot_be_cancelled() {
    runs::a_run_being_reported_cannot_be_cancelled::<Harness>().await;
}

#[tokio::test]
async fn a_run_left_reporting_fails_in_its_executor_once_its_deadline_passes() {
    runs::a_run_left_reporting_fails_in_its_executor_once_its_deadline_passes::<Harness>().await;
}

#[tokio::test]
async fn a_stopped_run_takes_the_uploads_and_one_report_of_its_runner_and_writes_nothing() {
    runs::a_stopped_run_takes_the_uploads_and_one_report_of_its_runner_and_writes_nothing::<Harness>().await;
}

#[tokio::test]
async fn a_report_changing_a_path_the_run_could_not_change_is_refused() {
    runs::a_report_changing_a_path_the_run_could_not_change_is_refused::<Harness>().await;
}

#[tokio::test]
async fn cache_refs_move_after_a_non_zero_exit_and_stay_after_a_timeout_or_an_executor_failure() {
    runs::cache_refs_move_after_a_non_zero_exit_and_stay_after_a_timeout_or_an_executor_failure::<
        Harness,
    >()
    .await;
}

#[tokio::test]
async fn the_lowest_registration_takes_a_job() {
    runs::the_lowest_registration_takes_a_job::<Harness>().await;
}

#[tokio::test]
async fn expiry_spares_a_workspace_with_a_run_in_progress() {
    runs::expiry_spares_a_workspace_with_a_run_in_progress::<Harness>().await;
}

#[tokio::test]
async fn discarding_a_workspace_cancels_its_run() {
    runs::discarding_a_workspace_cancels_its_run::<Harness>().await;
}

#[tokio::test]
async fn a_pool_routes_runs_by_kind_repository_and_isolation() {
    runs::a_pool_routes_runs_by_kind_repository_and_isolation::<Harness>().await;
}

#[tokio::test]
async fn a_run_seeds_only_from_a_ref_its_check_still_declares() {
    runs::a_run_seeds_only_from_a_ref_its_check_still_declares::<Harness>().await;
}
