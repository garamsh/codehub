//! An organisation's members, teams and grants as its admins read them, through the PostgreSQL
//! adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::member_listings;

#[tokio::test]
async fn an_admin_reads_the_members_and_teams_a_page_at_a_time() {
    member_listings::an_admin_reads_the_members_and_teams_a_page_at_a_time::<Harness>().await;
}

#[tokio::test]
async fn an_admin_reads_who_holds_grants_in_a_repository() {
    member_listings::an_admin_reads_who_holds_grants_in_a_repository::<Harness>().await;
}

#[tokio::test]
async fn only_an_admin_reads_members_teams_and_grants() {
    member_listings::only_an_admin_reads_members_teams_and_grants::<Harness>().await;
}

#[tokio::test]
async fn a_deleted_organisation_lists_no_members_teams_or_grants() {
    member_listings::a_deleted_organisation_lists_no_members_teams_or_grants::<Harness>().await;
}

#[tokio::test]
async fn an_admin_reads_the_members_of_a_team_a_page_at_a_time() {
    member_listings::an_admin_reads_the_members_of_a_team_a_page_at_a_time::<Harness>().await;
}
