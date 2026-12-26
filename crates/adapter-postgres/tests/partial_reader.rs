//! What a caller who may read part of a repository is shown of its checks, through the PostgreSQL
//! adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::partial_reader;

#[tokio::test]
async fn a_partial_reader_sees_the_checks_it_may_read_and_their_output_within_their_scope() {
    partial_reader::a_partial_reader_sees_the_checks_it_may_read_and_their_output_within_their_scope::<Harness>().await;
}

#[tokio::test]
async fn a_partial_readers_plan_names_only_what_it_may_read() {
    partial_reader::a_partial_readers_plan_names_only_what_it_may_read::<Harness>().await;
}

#[tokio::test]
async fn a_partial_reader_is_shown_only_the_conflicting_paths_it_may_read() {
    partial_reader::a_partial_reader_is_shown_only_the_conflicting_paths_it_may_read::<Harness>()
        .await;
}

#[tokio::test]
async fn a_landing_that_adds_a_check_reading_beyond_its_author_is_refused() {
    partial_reader::a_landing_that_adds_a_check_reading_beyond_its_author_is_refused::<Harness>()
        .await;
}
