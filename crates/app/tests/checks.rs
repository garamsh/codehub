//! Checks queued on landing and run by runners, through the in-memory adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::checks;

#[tokio::test]
async fn landing_queues_one_job_per_defined_check() {
    checks::landing_queues_one_job_per_defined_check::<Harness>().await;
}

#[tokio::test]
async fn a_landing_without_a_checks_file_queues_nothing_and_is_last_green() {
    checks::a_landing_without_a_checks_file_queues_nothing_and_is_last_green::<Harness>().await;
}

#[tokio::test]
async fn a_landing_with_only_non_blocking_checks_is_last_green() {
    checks::a_landing_with_only_non_blocking_checks_is_last_green::<Harness>().await;
}

#[tokio::test]
async fn an_unreadable_checks_file_gives_one_failed_blocking_job() {
    checks::an_unreadable_checks_file_gives_one_failed_blocking_job::<Harness>().await;
}

#[tokio::test]
async fn a_bot_acting_for_a_runner_claims_and_reports_no_job() {
    checks::a_bot_acting_for_a_runner_claims_and_reports_no_job::<Harness>().await;
}

#[tokio::test]
async fn last_green_moves_once_every_blocking_check_passed() {
    checks::last_green_moves_once_every_blocking_check_passed::<Harness>().await;
}

#[tokio::test]
async fn last_green_never_moves_backward() {
    checks::last_green_never_moves_backward::<Harness>().await;
}

#[tokio::test]
async fn a_failure_in_a_folder_does_not_hold_back_another_folder() {
    checks::a_failure_in_a_folder_does_not_hold_back_another_folder::<Harness>().await;
}

#[tokio::test]
async fn a_failed_needed_check_holds_back_the_folder_that_needs_it() {
    checks::a_failed_needed_check_holds_back_the_folder_that_needs_it::<Harness>().await;
}

#[tokio::test]
async fn a_folder_last_green_never_moves_backward() {
    checks::a_folder_last_green_never_moves_backward::<Harness>().await;
}

#[tokio::test]
async fn a_folder_last_green_is_created_and_removed() {
    checks::a_folder_last_green_is_created_and_removed::<Harness>().await;
}

#[tokio::test]
async fn a_folder_last_green_takes_read_on_the_folder() {
    checks::a_folder_last_green_takes_read_on_the_folder::<Harness>().await;
}

#[tokio::test]
async fn a_heartbeat_extends_the_lease() {
    checks::a_heartbeat_extends_the_lease::<Harness>().await;
}

#[tokio::test]
async fn a_job_whose_lease_lapses_is_queued_again() {
    checks::a_job_whose_lease_lapses_is_queued_again::<Harness>().await;
}

#[tokio::test]
async fn a_job_past_its_deadline_times_out() {
    checks::a_job_past_its_deadline_times_out::<Harness>().await;
}

#[tokio::test]
async fn a_cancelled_job_tells_its_runner_to_stop() {
    checks::a_cancelled_job_tells_its_runner_to_stop::<Harness>().await;
}

#[tokio::test]
async fn checks_are_visible_to_readers_and_cancelled_by_administrators() {
    checks::checks_are_visible_to_readers_and_cancelled_by_administrators::<Harness>().await;
}

#[tokio::test]
async fn only_a_failed_blocking_check_keeps_a_changeset_from_last_green() {
    checks::only_a_failed_blocking_check_keeps_a_changeset_from_last_green::<Harness>().await;
}

#[tokio::test]
async fn a_heartbeat_past_the_deadline_answers_timed_out() {
    checks::a_heartbeat_past_the_deadline_answers_timed_out::<Harness>().await;
}

#[tokio::test]
async fn main_is_served_as_a_ref() {
    checks::main_is_served_as_a_ref::<Harness>().await;
}

#[tokio::test]
async fn checks_files_in_every_folder_queue_their_checks() {
    checks::checks_files_in_every_folder_queue_their_checks::<Harness>().await;
}

#[tokio::test]
async fn a_queued_job_carries_the_needs_of_its_check() {
    checks::a_queued_job_carries_the_needs_of_its_check::<Harness>().await;
}

#[tokio::test]
async fn a_need_naming_no_check_gives_one_failed_blocking_job() {
    checks::a_need_naming_no_check_gives_one_failed_blocking_job::<Harness>().await;
}

#[tokio::test]
async fn a_cycle_of_needs_gives_one_failed_blocking_job() {
    checks::a_cycle_of_needs_gives_one_failed_blocking_job::<Harness>().await;
}

#[tokio::test]
async fn a_landing_that_changes_one_folder_queues_only_its_checks() {
    checks::a_landing_that_changes_one_folder_queues_only_its_checks::<Harness>().await;
}

#[tokio::test]
async fn a_check_whose_key_passed_is_not_queued_again() {
    checks::a_check_whose_key_passed_is_not_queued_again::<Harness>().await;
}

#[tokio::test]
async fn a_failed_run_is_not_cached() {
    checks::a_failed_run_is_not_cached::<Harness>().await;
}

#[tokio::test]
async fn a_check_is_keyed_over_the_keys_of_the_checks_it_needs() {
    checks::a_check_is_keyed_over_the_keys_of_the_checks_it_needs::<Harness>().await;
}

#[tokio::test]
async fn a_check_is_queued_once_every_check_it_needs_has_passed() {
    checks::a_check_is_queued_once_every_check_it_needs_has_passed::<Harness>().await;
}

#[tokio::test]
async fn a_check_whose_need_failed_is_skipped_and_never_queued() {
    checks::a_check_whose_need_failed_is_skipped_and_never_queued::<Harness>().await;
}

#[tokio::test]
async fn a_skipped_blocking_check_keeps_last_green_back_and_reverts_nothing() {
    checks::a_skipped_blocking_check_keeps_last_green_back_and_reverts_nothing::<Harness>().await;
}

#[tokio::test]
async fn cancelling_a_check_skips_the_checks_that_need_it() {
    checks::cancelling_a_check_skips_the_checks_that_need_it::<Harness>().await;
}

#[tokio::test]
async fn a_plan_runs_what_the_draft_changes_and_takes_the_rest_from_the_cache() {
    checks::a_plan_runs_what_the_draft_changes_and_takes_the_rest_from_the_cache::<Harness>().await;
}

#[tokio::test]
async fn a_plan_gives_a_check_a_reason_for_each_need_that_runs_and_none_for_one_cached() {
    checks::a_plan_gives_a_check_a_reason_for_each_need_that_runs_and_none_for_one_cached::<Harness>().await;
}

#[tokio::test]
async fn a_plan_gives_each_check_the_key_its_landing_gave() {
    checks::a_plan_gives_each_check_the_key_its_landing_gave::<Harness>().await;
}

#[tokio::test]
async fn a_plan_names_a_check_that_never_passed_and_refuses_a_draft_it_cannot_read() {
    checks::a_plan_names_a_check_that_never_passed_and_refuses_a_draft_it_cannot_read::<Harness>()
        .await;
}

#[tokio::test]
async fn a_job_is_granted_the_files_its_inputs_match_and_no_others() {
    checks::a_job_is_granted_the_files_its_inputs_match_and_no_others::<Harness>().await;
}

#[tokio::test]
async fn a_job_is_granted_the_outputs_of_the_checks_it_needs() {
    checks::a_job_is_granted_the_outputs_of_the_checks_it_needs::<Harness>().await;
}

#[tokio::test]
async fn a_check_is_rekeyed_when_the_output_of_a_check_it_needs_changes() {
    checks::a_check_is_rekeyed_when_the_output_of_a_check_it_needs_changes::<Harness>().await;
}

#[tokio::test]
async fn a_jobs_grants_are_signed_for_a_job_and_a_clients_for_a_client() {
    checks::a_jobs_grants_are_signed_for_a_job_and_a_clients_for_a_client::<Harness>().await;
}

#[tokio::test]
async fn a_pass_naming_content_the_job_neither_holds_nor_was_sent_is_a_failure() {
    checks::a_pass_naming_content_the_job_neither_holds_nor_was_sent_is_a_failure::<Harness>()
        .await;
}

#[tokio::test]
async fn a_cache_file_a_job_was_told_it_holds_stays_reportable_after_the_cache_ref_moves() {
    checks::a_cache_file_a_job_was_told_it_holds_stays_reportable_after_the_cache_ref_moves::<
        Harness,
    >()
    .await;
}

#[tokio::test]
async fn a_pass_with_files_the_store_lacks_is_a_failure() {
    checks::a_pass_with_files_the_store_lacks_is_a_failure::<Harness>().await;
}

#[tokio::test]
async fn a_cache_ref_advances_only_on_a_pass_at_a_later_landing() {
    checks::a_cache_ref_advances_only_on_a_pass_at_a_later_landing::<Harness>().await;
}

#[tokio::test]
async fn a_cache_ref_moves_only_from_the_changeset_it_records() {
    checks::a_cache_ref_moves_only_from_the_changeset_it_records::<Harness>().await;
}

#[tokio::test]
async fn a_renamed_or_narrowed_check_starts_from_an_empty_cache() {
    checks::a_renamed_or_narrowed_check_starts_from_an_empty_cache::<Harness>().await;
}

#[tokio::test]
async fn a_file_made_executable_runs_its_checks_again() {
    checks::a_file_made_executable_runs_its_checks_again::<Harness>().await;
}

#[tokio::test]
async fn a_claim_reads_only_the_trees_its_inputs_reach() {
    checks::a_claim_reads_only_the_trees_its_inputs_reach::<Harness>().await;
}

#[tokio::test]
async fn a_check_that_declares_other_inputs_or_needs_starts_from_an_empty_cache() {
    checks::a_check_that_declares_other_inputs_or_needs_starts_from_an_empty_cache::<Harness>()
        .await;
}

#[tokio::test]
async fn a_late_job_of_an_older_definition_leaves_the_newer_cache() {
    checks::a_late_job_of_an_older_definition_leaves_the_newer_cache::<Harness>().await;
}
