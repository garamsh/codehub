//! The release refs through the PostgreSQL adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::release_refs;

#[tokio::test]
async fn a_release_ref_is_created_only_at_or_before_last_green() {
    release_refs::a_release_ref_is_created_only_at_or_before_last_green::<Harness>().await;
}

#[tokio::test]
async fn a_release_ref_keeps_its_folder_and_is_bounded_by_it() {
    release_refs::a_release_ref_keeps_its_folder_and_is_bounded_by_it::<Harness>().await;
}

#[tokio::test]
async fn a_release_ref_moves_only_forward() {
    release_refs::a_release_ref_moves_only_forward::<Harness>().await;
}

#[tokio::test]
async fn a_release_ref_changes_only_from_where_it_is_expected() {
    release_refs::a_release_ref_changes_only_from_where_it_is_expected::<Harness>().await;
}

#[tokio::test]
async fn a_deleted_release_ref_may_be_created_again() {
    release_refs::a_deleted_release_ref_may_be_created_again::<Harness>().await;
}

#[tokio::test]
async fn release_refs_are_read_with_read_and_changed_with_release() {
    release_refs::release_refs_are_read_with_read_and_changed_with_release::<Harness>().await;
}

#[tokio::test]
async fn release_is_its_own_action_on_the_whole_repository() {
    release_refs::release_is_its_own_action_on_the_whole_repository::<Harness>().await;
}

#[tokio::test]
async fn a_folder_reader_lists_no_other_folders_refs() {
    release_refs::a_folder_reader_lists_no_other_folders_refs::<Harness>().await;
}
