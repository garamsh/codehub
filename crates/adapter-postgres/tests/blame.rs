//! Reading a file's blame through the PostgreSQL adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::blame;

#[tokio::test]
async fn a_blame_of_a_linear_history_names_each_lines_changeset() {
    blame::a_blame_of_a_linear_history_names_each_lines_changeset::<Harness>().await;
}

#[tokio::test]
async fn a_blame_of_a_merge_takes_lines_from_its_second_parent() {
    blame::a_blame_of_a_merge_takes_lines_from_its_second_parent::<Harness>().await;
}

#[tokio::test]
async fn a_blame_of_a_binary_file_answers_binary() {
    blame::a_blame_of_a_binary_file_answers_binary::<Harness>().await;
}

#[tokio::test]
async fn a_second_blame_query_computes_nothing_new() {
    blame::a_second_blame_query_computes_nothing_new::<Harness>().await;
}
