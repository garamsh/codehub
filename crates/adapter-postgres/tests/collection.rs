//! Collection (ADR 0083) against PostgreSQL.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::collection;

#[tokio::test]
async fn nothing_reachable_is_marked() {
    collection::nothing_reachable_is_marked::<Harness>().await;
}

#[tokio::test]
async fn an_abandoned_upload_is_deleted_a_grace_after_it_was_marked() {
    collection::an_abandoned_upload_is_deleted_a_grace_after_it_was_marked::<Harness>().await;
}

#[tokio::test]
async fn an_accepted_upload_outlives_the_grace_and_is_recorded_as_it_is() {
    collection::an_accepted_upload_outlives_the_grace_and_is_recorded_as_it_is::<Harness>().await;
}

#[tokio::test]
async fn a_reference_between_the_passes_keeps_the_object() {
    collection::a_reference_between_the_passes_keeps_the_object::<Harness>().await;
}

#[tokio::test]
async fn a_claimed_object_is_answered_as_missing() {
    collection::a_claimed_object_is_answered_as_missing::<Harness>().await;
}

#[tokio::test]
async fn a_mark_is_removed_by_a_reference_until_it_is_claimed() {
    collection::a_mark_is_removed_by_a_reference_until_it_is_claimed::<Harness>().await;
}

#[tokio::test]
async fn a_tree_a_file_holds_the_bytes_of_is_still_followed() {
    collection::a_tree_a_file_holds_the_bytes_of_is_still_followed::<Harness>().await;
}

#[tokio::test]
async fn the_chunks_of_a_chunked_file_are_kept() {
    collection::the_chunks_of_a_chunked_file_are_kept::<Harness>().await;
}

#[tokio::test]
async fn a_file_only_a_proposal_names_is_kept() {
    collection::a_file_only_a_proposal_names_is_kept::<Harness>().await;
}

#[tokio::test]
async fn a_file_only_a_release_names_is_kept() {
    collection::a_file_only_a_release_names_is_kept::<Harness>().await;
}

#[tokio::test]
async fn a_workspace_cache_ref_is_kept() {
    collection::a_workspace_cache_ref_is_kept::<Harness>().await;
}

#[tokio::test]
async fn a_chunk_list_that_cannot_be_read_fails_the_sweep_and_deletes_nothing() {
    collection::a_chunk_list_that_cannot_be_read_fails_the_sweep_and_deletes_nothing::<Harness>()
        .await;
}

#[tokio::test]
async fn a_tree_that_cannot_be_read_fails_the_sweep_and_deletes_nothing() {
    collection::a_tree_that_cannot_be_read_fails_the_sweep_and_deletes_nothing::<Harness>().await;
}

#[tokio::test]
async fn a_due_mark_on_a_live_object_is_removed_and_the_object_kept() {
    collection::a_due_mark_on_a_live_object_is_removed_and_the_object_kept::<Harness>().await;
}

#[tokio::test]
async fn a_sweep_renews_its_claim_while_it_reads_the_trees() {
    collection::a_sweep_renews_its_claim_while_it_reads_the_trees::<Harness>().await;
}

#[tokio::test]
async fn a_sweep_that_lost_its_claim_deletes_nothing() {
    collection::a_sweep_that_lost_its_claim_deletes_nothing::<Harness>().await;
}

#[tokio::test]
async fn what_every_run_was_sent_is_kept() {
    collection::what_every_run_was_sent_is_kept::<Harness>().await;
}

#[tokio::test]
async fn what_a_run_was_sent_and_reported_is_kept() {
    collection::what_a_run_was_sent_and_reported_is_kept::<Harness>().await;
}

#[tokio::test]
async fn a_job_s_output_tree_is_kept() {
    collection::a_job_s_output_tree_is_kept::<Harness>().await;
}
