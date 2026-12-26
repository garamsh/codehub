//! Job secrets, set and listed under the `secrets` action and handed to trusted jobs alone,
//! through the PostgreSQL adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::secrets;

#[tokio::test]
async fn a_holder_of_secrets_sets_lists_and_removes_them() {
    secrets::a_holder_of_secrets_sets_lists_and_removes_them::<Harness>().await;
}

#[tokio::test]
async fn secrets_is_asked_and_write_does_not_include_it() {
    secrets::secrets_is_asked_and_write_does_not_include_it::<Harness>().await;
}

#[tokio::test]
async fn setting_a_secret_without_a_key_is_refused() {
    secrets::setting_a_secret_without_a_key_is_refused::<Harness>().await;
}

#[tokio::test]
async fn a_check_job_is_handed_the_secrets_and_a_run_is_refused() {
    secrets::a_check_job_is_handed_the_secrets_and_a_run_is_refused::<Harness>().await;
}

#[tokio::test]
async fn a_repository_holds_secrets_within_its_limits() {
    secrets::a_repository_holds_secrets_within_its_limits::<Harness>().await;
}

#[tokio::test]
async fn a_bot_administers_no_secrets_and_the_decision_point_is_not_asked() {
    secrets::a_bot_administers_no_secrets_and_the_decision_point_is_not_asked::<Harness>().await;
}
