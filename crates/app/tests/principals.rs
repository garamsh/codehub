//! Principals named by an opaque id, with the identities linked to them (ADR 0091).

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::principals;

#[tokio::test]
async fn an_identity_resolves_to_one_principal_named_by_a_uuidv7() {
    principals::an_identity_resolves_to_one_principal_named_by_a_uuidv7::<Harness>().await;
}

#[tokio::test]
async fn a_second_identity_linked_to_a_principal_authenticates_as_it() {
    principals::a_second_identity_linked_to_a_principal_authenticates_as_it::<Harness>().await;
}

#[tokio::test]
async fn an_identity_is_linked_to_at_most_one_principal() {
    principals::an_identity_is_linked_to_at_most_one_principal::<Harness>().await;
}

#[tokio::test]
async fn an_identity_resolved_at_once_by_many_callers_is_one_principal() {
    principals::an_identity_resolved_at_once_by_many_callers_is_one_principal::<Harness>().await;
}

#[tokio::test]
async fn an_id_no_principal_has_is_neither_a_member_nor_a_runner() {
    principals::an_id_no_principal_has_is_neither_a_member_nor_a_runner::<Harness>().await;
}
