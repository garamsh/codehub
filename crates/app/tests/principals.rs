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

#[tokio::test]
async fn a_workload_registered_by_its_spiffe_id_authenticates_as_its_principal() {
    principals::a_workload_registered_by_its_spiffe_id_authenticates_as_its_principal::<Harness>()
        .await;
}

#[tokio::test]
async fn an_unregistered_spiffe_id_is_refused_and_leaves_no_principal() {
    principals::an_unregistered_spiffe_id_is_refused_and_leaves_no_principal::<Harness>().await;
}

#[tokio::test]
async fn a_spiffe_id_not_granted_to_the_organisation_is_refused_and_leaves_no_principal() {
    principals::a_spiffe_id_not_granted_to_the_organisation_is_refused_and_leaves_no_principal::<
        Harness,
    >()
    .await;
}

#[tokio::test]
async fn a_principal_linked_to_a_spiffe_id_not_granted_is_refused_by_its_id() {
    principals::a_principal_linked_to_a_spiffe_id_not_granted_is_refused_by_its_id::<Harness>()
        .await;
}

#[tokio::test]
async fn a_bearer_token_issued_by_a_trust_domain_is_refused() {
    principals::a_bearer_token_issued_by_a_trust_domain_is_refused::<Harness>().await;
}
