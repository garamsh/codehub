//! The job token over time, through the PostgreSQL adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::job_api;

#[tokio::test]
async fn a_job_token_is_refused_once_its_lease_lapses() {
    job_api::a_job_token_is_refused_once_its_lease_lapses::<Harness>().await;
}

#[tokio::test]
async fn a_job_token_is_refused_once_its_job_times_out() {
    job_api::a_job_token_is_refused_once_its_job_times_out::<Harness>().await;
}
