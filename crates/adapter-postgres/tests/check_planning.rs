//! The check planning port, through the PostgreSQL adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::check_planning;

#[tokio::test]
async fn a_check_recorded_twice_in_a_changeset_keeps_its_first_job() {
    check_planning::a_check_recorded_twice_in_a_changeset_keeps_its_first_job::<Harness>().await;
}

#[tokio::test]
async fn only_a_waiting_job_is_resolved() {
    check_planning::only_a_waiting_job_is_resolved::<Harness>().await;
}

#[tokio::test]
async fn the_result_cache_answers_only_a_run_that_passed() {
    check_planning::the_result_cache_answers_only_a_run_that_passed::<Harness>().await;
}

#[tokio::test]
async fn a_check_recorded_as_failed_keeps_the_job_it_has() {
    check_planning::a_check_recorded_as_failed_keeps_the_job_it_has::<Harness>().await;
}

#[tokio::test]
async fn one_job_of_a_changeset_reserves_its_revert() {
    check_planning::one_job_of_a_changeset_reserves_its_revert::<Harness>().await;
}

#[tokio::test]
async fn a_later_revert_record_replaces_the_earlier() {
    check_planning::a_later_revert_record_replaces_the_earlier::<Harness>().await;
}

#[tokio::test]
async fn the_jobs_of_a_changeset_are_its_own_oldest_first() {
    check_planning::the_jobs_of_a_changeset_are_its_own_oldest_first::<Harness>().await;
}
