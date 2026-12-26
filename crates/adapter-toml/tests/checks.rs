//! Checks queued on landing and run by runners, with the check definitions read from TOML.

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
