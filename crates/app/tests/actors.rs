//! The party acting for a principal, through the in-memory adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::actors;

#[tokio::test]
async fn a_bots_call_is_its_owners_principal_with_the_bot_beside_it() {
    actors::a_bots_call_is_its_owners_principal_with_the_bot_beside_it::<Harness>().await;
}

#[tokio::test]
async fn a_workspace_a_bot_opens_records_the_bot() {
    actors::a_workspace_a_bot_opens_records_the_bot::<Harness>().await;
}

#[tokio::test]
async fn a_run_a_bot_starts_records_the_bot() {
    actors::a_run_a_bot_starts_records_the_bot::<Harness>().await;
}

#[tokio::test]
async fn a_changeset_a_bot_lands_names_the_bot_in_its_author() {
    actors::a_changeset_a_bot_lands_names_the_bot_in_its_author::<Harness>().await;
}

#[tokio::test]
async fn a_changeset_a_bot_proposes_names_the_bot_in_its_author() {
    actors::a_changeset_a_bot_proposes_names_the_bot_in_its_author::<Harness>().await;
}
