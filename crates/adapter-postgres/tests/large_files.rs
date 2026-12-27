//! Files above 8 MiB (ADR 0113 "Large files", ADR 0126) against PostgreSQL.

#[cfg(test)]
pub mod common;

use common::Harness;
use sqlx::PgPool;
use test_support::contract::{Deployment, large_files};

#[tokio::test]
async fn a_large_file_is_recorded_only_once_the_worker_has_named_it() {
    large_files::a_large_file_is_recorded_only_once_the_worker_has_named_it::<Harness>().await;
}

#[tokio::test]
async fn a_file_a_stopped_worker_was_naming_is_named_by_another_once_its_claim_ends() {
    large_files::a_file_a_stopped_worker_was_naming_is_named_by_another_once_its_claim_ends::<
        Harness,
    >()
    .await;
}

#[tokio::test]
async fn another_principals_registration_is_answered_as_none() {
    large_files::another_principals_registration_is_answered_as_none::<Harness>().await;
}

#[tokio::test]
async fn a_chunk_kept_at_a_path_the_caller_may_not_read_is_missing() {
    large_files::a_chunk_kept_at_a_path_the_caller_may_not_read_is_missing::<Harness>().await;
}

#[tokio::test]
async fn a_list_that_misstates_a_size_is_refused() {
    large_files::a_list_that_misstates_a_size_is_refused::<Harness>().await;
}

#[tokio::test]
async fn the_sweep_leaves_the_uploads_of_a_pending_registration() {
    large_files::the_sweep_leaves_the_uploads_of_a_pending_registration::<Harness>().await;
}

#[tokio::test]
async fn the_registrations_of_an_ended_holder_go_with_its_holds() {
    large_files::the_registrations_of_an_ended_holder_go_with_its_holds::<Harness>().await;
}

#[tokio::test]
async fn a_file_uploaded_more_slowly_than_a_grant_stands_is_named() {
    large_files::a_file_uploaded_more_slowly_than_a_grant_stands_is_named::<Harness>().await;
}

#[tokio::test]
async fn a_named_file_registered_again_keeps_its_list_held_past_the_sweep() {
    large_files::a_named_file_registered_again_keeps_its_list_held_past_the_sweep::<Harness>()
        .await;
}

#[tokio::test]
async fn a_named_file_whose_list_is_no_longer_held_is_named_anew() {
    large_files::a_named_file_whose_list_is_no_longer_held_is_named_anew::<Harness>().await;
}

#[tokio::test]
async fn a_file_refused_for_its_stated_size_is_registered_anew_at_its_true_size() {
    large_files::a_file_refused_for_its_stated_size_is_registered_anew_at_its_true_size::<Harness>(
    )
    .await;
}

#[tokio::test]
async fn a_landing_of_a_named_file_reads_none_of_its_chunks() {
    large_files::a_landing_of_a_named_file_reads_none_of_its_chunks::<Harness>().await;
}

#[tokio::test]
async fn a_file_named_with_nothing_kept_is_read_once() {
    large_files::a_file_named_with_nothing_kept_is_read_once::<Harness>().await;
}

#[tokio::test]
async fn a_merged_file_stored_in_chunks_is_not_read_again() {
    large_files::a_merged_file_stored_in_chunks_is_not_read_again::<Harness>().await;
}

#[tokio::test]
async fn a_chunk_read_back_as_other_bytes_lands_nothing_and_keeps_nothing() {
    large_files::a_chunk_read_back_as_other_bytes_lands_nothing_and_keeps_nothing::<Harness>()
        .await;
}

/// The migration that makes `store.chunk_list_sha256` copies the SHA-256 of each file already
/// named, once however many holders registered its list, and none of a file still pending.
#[tokio::test]
async fn the_files_named_before_the_table_are_copied_into_it() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let pool = PgPool::connect(&harness.url()).await.unwrap();
    let repository = i64::try_from(repo.id.value()).unwrap();
    sqlx::raw_sql("drop schema store cascade")
        .execute(&pool)
        .await
        .unwrap();
    // Two jobs registered one list, which is named, and one registered another, which is not.
    for (id, job, list, sha256) in [
        (1_u8, 1_i64, 7_u8, Some(9_u8)),
        (2, 2, 7, Some(9)),
        (3, 1, 8, None),
    ] {
        sqlx::query(
            "insert into chunked_files \
             (repository, id, job, list, chunks, size, sha256, registered_at) \
             values ($1, $2, $3, $4, $2, 0, $5, 0)",
        )
        .bind(repository)
        .bind(vec![id; 16])
        .bind(job)
        .bind(vec![list; 32])
        .bind(sha256.map(|byte| vec![byte; 32]))
        .execute(&pool)
        .await
        .unwrap();
    }

    sqlx::raw_sql(include_str!("../migrations/0056_chunk_list_sha256.sql"))
        .execute(&pool)
        .await
        .unwrap();

    let copied: Vec<(i64, Vec<u8>, Vec<u8>)> =
        sqlx::query_as("select repository, list, sha256 from store.chunk_list_sha256")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(copied, vec![(repository, vec![7; 32], vec![9; 32])]);
    pool.close().await;
}
