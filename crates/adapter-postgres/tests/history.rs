//! Reading a path's history through the PostgreSQL adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::history;

#[tokio::test]
async fn a_path_history_query_returns_its_version_chain_newest_first() {
    history::a_path_history_query_returns_its_version_chain_newest_first::<Harness>().await;
}

#[tokio::test]
async fn a_history_query_without_a_changeset_reads_at_main() {
    history::a_history_query_without_a_changeset_reads_at_main::<Harness>().await;
}

#[tokio::test]
async fn a_history_query_returns_each_versions_landing_message() {
    history::a_history_query_returns_each_versions_landing_message::<Harness>().await;
}

#[tokio::test]
async fn each_landing_records_its_changesets_skip_entry() {
    history::each_landing_records_its_changesets_skip_entry::<Harness>().await;
}

#[tokio::test]
async fn ancestry_follows_first_parents_and_derives_missing_entries() {
    history::ancestry_follows_first_parents_and_derives_missing_entries::<Harness>().await;
}

#[tokio::test]
async fn a_history_through_a_merge_lists_each_version_once_in_order() {
    history::a_history_through_a_merge_lists_each_version_once_in_order::<Harness>().await;
}

#[tokio::test]
async fn a_history_orders_versions_of_one_timestamp_by_changeset() {
    history::a_history_orders_versions_of_one_timestamp_by_changeset::<Harness>().await;
}

#[tokio::test]
async fn a_first_parent_history_follows_the_first_previous_version() {
    history::a_first_parent_history_follows_the_first_previous_version::<Harness>().await;
}
