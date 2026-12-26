//! A check's job's identity token, through the in-memory adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::identity_tokens;

#[tokio::test]
async fn a_check_job_is_issued_its_identity_token_and_a_run_is_refused() {
    identity_tokens::a_check_job_is_issued_its_identity_token_and_a_run_is_refused::<Harness>()
        .await;
}

#[tokio::test]
async fn a_job_claimed_again_is_issued_its_next_attempt() {
    identity_tokens::a_job_claimed_again_is_issued_its_next_attempt::<Harness>().await;
}

#[tokio::test]
async fn no_identity_token_is_issued_where_none_is_configured() {
    identity_tokens::no_identity_token_is_issued_where_none_is_configured::<Harness>().await;
}

#[tokio::test]
async fn a_check_in_a_folder_whose_name_is_not_utf_8_is_refused_a_token() {
    identity_tokens::a_check_in_a_folder_whose_name_is_not_utf_8_is_refused_a_token::<Harness>()
        .await;
}
