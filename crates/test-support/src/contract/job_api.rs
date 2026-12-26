//! The job token over time (ADR 0077): refused from the moment its claim's lease or its job's
//! deadline passes, whether or not an expiry has acted on it, and never revived by a later claim.

use crate::contract::runner_deployment::{
    LEASE, RunnerDeployment, check, land_checks, organisation, runner,
};
use app::domain::organisation::principal::Caller;
use app::port::driving::checks::job_api::JobApi;
use app::port::driving::checks::jobs::{Claimed, Jobs, JobsError};

/// A deployment with one queued job of a check that times out after `timeout` seconds, claimed at
/// 0 by the returned runner.
async fn claimed<H: RunnerDeployment>(timeout: u64) -> (H, Caller, Claimed) {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let spec = check("unit").timing_out_after(timeout);
    land_checks(&repo, &ada, "checks", &[spec]).await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let claimed = harness.jobs().claim(&bot, 0).await.unwrap().unwrap();
    (harness, bot, claimed)
}

async fn refused<H: RunnerDeployment>(harness: &H, claimed: &Claimed, now: i64) -> bool {
    let described = harness
        .jobs()
        .describe(claimed.job.id, &claimed.token, now)
        .await;
    match described {
        Ok(_) => false,
        Err(JobsError::TokenRefused) => true,
        Err(other) => panic!("describe: {other}"),
    }
}

/// The token is served up to the lease's end and refused from it; the next claim of the job issues
/// another token and does not revive this one.
pub async fn a_job_token_is_refused_once_its_lease_lapses<H: RunnerDeployment>() {
    let (harness, bot, first) = claimed::<H>(600).await;

    assert!(!refused(&harness, &first, LEASE - 1).await);
    assert!(refused(&harness, &first, LEASE).await);

    let again = harness.jobs().claim(&bot, LEASE).await.unwrap().unwrap();
    assert_eq!(again.job.id, first.job.id);
    assert_ne!(again.token, first.token);
    assert!(refused(&harness, &first, LEASE).await);
    assert!(!refused(&harness, &again, LEASE).await);
}

/// The token is refused from the job's deadline, while heartbeats still hold its lease.
pub async fn a_job_token_is_refused_once_its_job_times_out<H: RunnerDeployment>() {
    let (harness, bot, held) = claimed::<H>(40).await;
    harness
        .jobs()
        .heartbeat(&bot, held.job.id, 20)
        .await
        .unwrap();

    assert!(!refused(&harness, &held, 39).await);
    assert!(refused(&harness, &held, 40).await);
}
