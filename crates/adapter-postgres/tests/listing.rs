//! Listing organisations and repositories, and describing a repository, through the PostgreSQL adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::listing;

#[tokio::test]
async fn a_members_listing_pages_as_if_only_what_it_reads_were_there() {
    listing::a_members_listing_pages_as_if_only_what_it_reads_were_there::<Harness>().await;
}

#[tokio::test]
async fn an_outside_decides_what_a_listing_holds_one_call_a_window() {
    listing::an_outside_decides_what_a_listing_holds_one_call_a_window::<Harness>().await;
}

#[tokio::test]
async fn paging_while_repositories_come_and_go_shows_each_that_stayed_once() {
    listing::paging_while_repositories_come_and_go_shows_each_that_stayed_once::<Harness>().await;
}

#[tokio::test]
async fn a_listed_repository_carries_its_description_publicity_and_main() {
    listing::a_listed_repository_carries_its_description_publicity_and_main::<Harness>().await;
}

#[tokio::test]
async fn organisations_are_those_held_a_role_in_and_not_deleted() {
    listing::organisations_are_those_held_a_role_in_and_not_deleted::<Harness>().await;
}

#[tokio::test]
async fn an_outside_decides_which_organisations_are_listed() {
    listing::an_outside_decides_which_organisations_are_listed::<Harness>().await;
}

#[tokio::test]
async fn only_an_admin_describes_a_repository() {
    listing::only_an_admin_describes_a_repository::<Harness>().await;
}

#[tokio::test]
async fn an_overview_is_refused_where_the_repository_is_not_read() {
    listing::an_overview_is_refused_where_the_repository_is_not_read::<Harness>().await;
}

#[tokio::test]
async fn a_listing_is_asked_a_hundred_names_at_a_time_whatever_the_limit() {
    listing::a_listing_is_asked_a_hundred_names_at_a_time_whatever_the_limit::<Harness>().await;
}

#[tokio::test]
async fn a_window_that_cannot_be_decided_fails_the_listing() {
    listing::a_window_that_cannot_be_decided_fails_the_listing::<Harness>().await;
}
