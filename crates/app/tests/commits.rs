//! The store's commits through the in-memory adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::commits;

#[tokio::test]
async fn a_commit_is_written_with_all_it_carries_and_held_an_hour() {
    commits::a_commit_is_written_with_all_it_carries_and_held_an_hour::<Harness>().await;
}

#[tokio::test]
async fn a_commit_removes_the_marks_of_what_it_adds_or_is_refused() {
    commits::a_commit_removes_the_marks_of_what_it_adds_or_is_refused::<Harness>().await;
}

#[tokio::test]
async fn a_landing_names_only_files_no_sweep_has_claimed() {
    commits::a_landing_names_only_files_no_sweep_has_claimed::<Harness>().await;
}
