//! Files above 8 MiB (ADR 0113 "Large files", ADR 0125) through the in-memory adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::large_files;

#[tokio::test]
async fn a_large_file_is_recorded_only_once_the_worker_has_named_it() {
    large_files::a_large_file_is_recorded_only_once_the_worker_has_named_it::<Harness>().await;
}

#[tokio::test]
async fn a_file_a_stopped_worker_was_naming_is_named_by_another_once_its_claim_ends() {
    large_files::a_file_a_stopped_worker_was_naming_is_named_by_another_once_its_claim_ends::<
        Harness,
    >()
    .await;
}

#[tokio::test]
async fn another_principals_registration_is_answered_as_none() {
    large_files::another_principals_registration_is_answered_as_none::<Harness>().await;
}

#[tokio::test]
async fn a_chunk_kept_at_a_path_the_caller_may_not_read_is_missing() {
    large_files::a_chunk_kept_at_a_path_the_caller_may_not_read_is_missing::<Harness>().await;
}

#[tokio::test]
async fn a_list_that_misstates_a_size_is_refused() {
    large_files::a_list_that_misstates_a_size_is_refused::<Harness>().await;
}

#[tokio::test]
async fn the_sweep_leaves_the_uploads_of_a_pending_registration() {
    large_files::the_sweep_leaves_the_uploads_of_a_pending_registration::<Harness>().await;
}

#[tokio::test]
async fn the_registrations_of_an_ended_holder_go_with_its_holds() {
    large_files::the_registrations_of_an_ended_holder_go_with_its_holds::<Harness>().await;
}
