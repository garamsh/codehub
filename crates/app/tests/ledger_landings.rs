//! What a landing reads and writes of the ledger, through the in-memory adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::landings;

#[tokio::test]
async fn a_landing_is_recorded_whole() {
    landings::a_landing_is_recorded_whole::<Harness>().await;
}

#[tokio::test]
async fn an_attempt_that_landed_answers_what_it_did() {
    landings::an_attempt_that_landed_answers_what_it_did::<Harness>().await;
}

#[tokio::test]
async fn an_attempt_that_did_something_else_is_refused() {
    landings::an_attempt_that_did_something_else_is_refused::<Harness>().await;
}

#[tokio::test]
async fn what_moved_main_without_a_record_is_recorded_as_one_move() {
    landings::what_moved_main_without_a_record_is_recorded_as_one_move::<Harness>().await;
}

#[tokio::test]
async fn a_commit_is_found_by_the_move_it_arrived_with() {
    landings::a_commit_is_found_by_the_move_it_arrived_with::<Harness>().await;
}

#[tokio::test]
async fn the_same_edits_name_the_version_that_had_them_first() {
    landings::the_same_edits_name_the_version_that_had_them_first::<Harness>().await;
}

#[tokio::test]
async fn a_landing_whose_grounds_changed_records_nothing() {
    landings::a_landing_whose_grounds_changed_records_nothing::<Harness>().await;
}

#[tokio::test]
async fn a_landing_whose_main_moved_on_and_back_records_nothing() {
    landings::a_landing_whose_main_moved_on_and_back_records_nothing::<Harness>().await;
}

#[tokio::test]
async fn a_landing_past_its_time_records_nothing() {
    landings::a_landing_past_its_time_records_nothing::<Harness>().await;
}

#[tokio::test]
async fn an_attempt_at_a_revert_is_of_the_landing_it_undoes() {
    landings::an_attempt_at_a_revert_is_of_the_landing_it_undoes::<Harness>().await;
}

#[tokio::test]
async fn only_a_revert_of_codehubs_own_uses_nobodys_permission() {
    landings::only_a_revert_of_codehubs_own_uses_nobodys_permission::<Harness>().await;
}

#[tokio::test]
async fn the_grounds_say_what_the_principal_holds() {
    landings::the_grounds_say_what_the_principal_holds::<Harness>().await;
}
