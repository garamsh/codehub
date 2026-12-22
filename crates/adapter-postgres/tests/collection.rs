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
