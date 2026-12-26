//! A check's job's identity token, through the PostgreSQL adapters.

#[cfg(test)]
pub mod common;

use std::sync::Arc;

use adapter_memory::MemoryIdentityTokenIssuance;
use app::port::driving::checks::job_api::JobApi;
use app::port::driving::checks::jobs::Jobs;
use app::use_case::checks::jobs::IdentityTokens;
use common::Harness;
use sqlx::{Connection, PgConnection};
use test_support::contract::Deployment;
use test_support::contract::identity_tokens;
use test_support::contract::runner_deployment::{
    RunnerDeployment, check, land_checks, organisation, runner,
};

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

/// A job a runner claimed before migration 0048 counted claims holds none; its token says it is
/// the first attempt, since that claim was its first that counts.
#[tokio::test]
async fn a_job_claimed_before_claims_were_counted_is_issued_its_first_attempt() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land_checks(&repo, &ada, "checks", &[check("unit")]).await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let issuance = Arc::new(MemoryIdentityTokenIssuance::default());
    let jobs = harness.jobs().with_identity_tokens(IdentityTokens {
        issuance: Arc::clone(&issuance) as _,
        audience: "sts.example.com".to_owned(),
        lifetime: 300,
    });
    let claimed = jobs.claim(&bot, 0).await.unwrap().unwrap();
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    // As the previous version's claim leaves the column added with its default.
    sqlx::query("update jobs set attempt = 0 where id = $1")
        .bind(i64::try_from(claimed.job.id.value()).unwrap())
        .execute(&mut connection)
        .await
        .unwrap();

    let token = jobs
        .identity_token(claimed.job.id, &claimed.token, 1)
        .await
        .unwrap();
    assert_eq!(issuance.carried_by(&token).unwrap().attempt, 1);
}
