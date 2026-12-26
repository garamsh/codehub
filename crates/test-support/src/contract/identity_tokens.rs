//! A check's job's identity token (ADR 0094): issued to the claim that holds the job, with the
//! claims of the job and the count of its claims, and to no run's job.

use std::sync::Arc;

use crate::contract::draft;
use crate::contract::runner_deployment::{
    LEASE, RunnerDeployment, check, land_checks, organisation, runner,
};
use adapter_memory::MemoryIdentityTokenIssuance;
use app::domain::checks::check::Command;
use app::domain::checks::job::JobId;
use app::domain::source::path::Path;
use app::port::driven::checks::identity_token_issuance::IdentityClaims;
use app::port::driving::checks::job_api::JobApi;
use app::port::driving::checks::jobs::{Jobs, JobsError};
use app::port::driving::checks::runs::{Runs, StartRun};
use app::use_case::checks::jobs::{IdentityTokens, JobsService};

/// The audience the scenarios configure.
const AUDIENCE: &str = "sts.example.com";

/// How long the scenarios' tokens are valid, in seconds.
const LIFETIME: u32 = 300;

/// The jobs port of `harness` issuing identity tokens through `issuance`.
fn issuing<H: RunnerDeployment>(
    harness: &H,
    issuance: &Arc<MemoryIdentityTokenIssuance>,
) -> JobsService {
    harness.jobs().with_identity_tokens(IdentityTokens {
        issuance: Arc::clone(issuance) as _,
        audience: AUDIENCE.to_owned(),
        lifetime: LIFETIME,
    })
}

/// A check's job is issued a token whose claims name its organisation, repository, ref, check,
/// job and attempt, trusted since it runs a changeset landed on `main`; a run's job, which names
/// no check, is refused one.
pub async fn a_check_job_is_issued_its_identity_token_and_a_run_is_refused<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land_checks(&repo, &ada, "checks", &[check("unit")]).await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let issuance = Arc::new(MemoryIdentityTokenIssuance::default());
    let jobs = issuing(&harness, &issuance);

    let claimed = jobs.claim(&bot, 0).await.unwrap().unwrap();
    let token = jobs
        .identity_token(claimed.job.id, &claimed.token, 5)
        .await
        .unwrap();
    assert_eq!(
        issuance.carried_by(&token),
        Some(IdentityClaims {
            audience: AUDIENCE.to_owned(),
            organisation: organisation("acme"),
            repository: "app".parse().unwrap(),
            reference: "main".to_owned(),
            check: claimed.job.check.id(),
            job: claimed.job.id,
            attempt: 1,
            trusted: true,
            issued_at: 5,
            expires_at: 5 + i64::from(LIFETIME),
        })
    );

    repo.stage(&ada, &draft("work"), &[("src/a", "a")]).await;
    harness
        .assembly()
        .runs()
        .start(
            &ada,
            repo.id,
            &draft("work"),
            StartRun {
                command: Command::new("make").unwrap(),
                prefix: None,
                add: ["src".parse::<Path>().unwrap()].into(),
                outputs: ["out".parse::<Path>().unwrap()].into(),
            },
        )
        .await
        .unwrap();
    let run = jobs.claim_run(&bot, 1).await.unwrap().unwrap();
    let job = JobId::new(run.run.id.value());
    assert_eq!(
        jobs.identity_token(job, &run.token, 2).await,
        Err(JobsError::NotACheck(job))
    );
}

/// Each claim of a job counts one more attempt: a job claimed again once its lease lapsed is
/// issued tokens of its second attempt, and the first claim's token is refused.
pub async fn a_job_claimed_again_is_issued_its_next_attempt<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land_checks(&repo, &ada, "checks", &[check("unit")]).await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let issuance = Arc::new(MemoryIdentityTokenIssuance::default());
    let jobs = issuing(&harness, &issuance);
    let first = jobs.claim(&bot, 0).await.unwrap().unwrap();
    let token = jobs
        .identity_token(first.job.id, &first.token, 1)
        .await
        .unwrap();
    assert_eq!(issuance.carried_by(&token).unwrap().attempt, 1);

    let again = jobs.claim(&bot, LEASE).await.unwrap().unwrap();
    assert_eq!(again.job.id, first.job.id);

    let token = jobs
        .identity_token(again.job.id, &again.token, LEASE)
        .await
        .unwrap();
    assert_eq!(issuance.carried_by(&token).unwrap().attempt, 2);
    assert_eq!(
        jobs.identity_token(first.job.id, &first.token, LEASE).await,
        Err(JobsError::TokenRefused)
    );
}

/// Where no key signs identity tokens, a job holding its claim is refused one, and no token
/// is asked of the issuance.
pub async fn no_identity_token_is_issued_where_none_is_configured<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land_checks(&repo, &ada, "checks", &[check("unit")]).await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let claimed = harness.jobs().claim(&bot, 0).await.unwrap().unwrap();

    assert_eq!(
        harness
            .jobs()
            .identity_token(claimed.job.id, &claimed.token, 1)
            .await,
        Err(JobsError::NoIdentityTokens)
    );
    // The control: the same claim is issued one where a key signs them.
    let issuance = Arc::new(MemoryIdentityTokenIssuance::default());
    let token = issuing(&harness, &issuance)
        .identity_token(claimed.job.id, &claimed.token, 1)
        .await
        .unwrap();
    assert!(issuance.carried_by(&token).is_some());
}
