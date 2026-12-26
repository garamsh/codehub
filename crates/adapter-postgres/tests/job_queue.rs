//! The job queue port, through the PostgreSQL adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::job_queue;

#[tokio::test]
async fn a_queued_job_is_claimed_leased_given_back_and_ended() {
    job_queue::a_queued_job_is_claimed_leased_given_back_and_ended::<Harness>().await;
}

#[tokio::test]
async fn a_waiting_job_is_claimed_by_nobody() {
    job_queue::a_waiting_job_is_claimed_by_nobody::<Harness>().await;
}
