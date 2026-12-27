//! A revert that loses the compare-and-swap on `main` is tried again, a bounded number of times.

#[cfg(test)]
pub mod common;

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use app::domain::checks::job::{JobResult, Outcome, Produced};
use app::domain::checks::revert::Revert;
use app::domain::store::address::Address;
use app::port::driven::checks::check_definitions::CheckDefinitions;
use app::port::driving::checks::jobs::{Jobs, JobsError};
use app::port::driving::checks::revert::RevertError;
use app::port::driving::workspaces::source_control::LandError;
use app::use_case::checks::jobs::{JobsAdapters, JobsService};
use app::use_case::checks::post_land_checks::{PostLandChecks, PostLandChecksAdapters};
use app::use_case::ledger::landing_attempts::LandingAttempts;
use common::Harness;
use ledger::port::driven::landings;
use ledger::port::driven::ledger::LedgerError;
use metrics_exporter_prometheus::PrometheusBuilder;
use test_support::contract::landings::Refusing;
use test_support::contract::runner_deployment::{
    RunnerDeployment, check, definitions, land, organisation, runner, text,
};
use test_support::contract::{Deployment, Repo};

/// The answer to a move of `main` that lost to another landing.
#[expect(
    clippy::unnecessary_wraps,
    reason = "a refusal is an answer or a failure of the ledger"
)]
const fn lost(
    landing: &ledger::domain::landing::Landing,
) -> Result<landings::Outcome, LedgerError> {
    Ok(landings::Outcome::Moved(landing.grounds.main))
}

fn failed() -> JobResult {
    JobResult {
        outcome: Outcome::Failed,
        exit_code: Some(1),
        output: Vec::new(),
    }
}

/// A repository whose latest changeset has a blocking check that a runner holds, and the landings
/// that lose `losses` moves of `main`.
#[cfg(test)]
async fn setup(
    harness: &Harness,
    losses: u32,
) -> (
    Repo<'_, Harness>,
    Address,
    app::domain::checks::job::JobId,
    Arc<Refusing>,
) {
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(harness, &ada, &organisation("acme"), "bot", &[]).await;
    land(&repo, &ada, "base", &[("a", "1\n")]).await.unwrap();
    let specs = [check("unit")];
    let body = text(&specs);
    harness.teach(&body, Ok(definitions(&specs)));
    let file = harness.definitions().file().to_string();
    let bad = land(&repo, &ada, "bad", &[(&file, &body), ("a", "2\n")])
        .await
        .unwrap();
    let job = harness.jobs().claim(&bot, 0).await.unwrap().unwrap().job.id;
    let losing = Refusing::new(harness.landings(), losses, lost);
    (repo, bad, job, losing)
}

#[cfg(test)]
async fn report(
    harness: &Harness,
    losing: &Arc<Refusing>,
    job: app::domain::checks::job::JobId,
    attempts: u32,
) -> Result<(), JobsError> {
    let checks = Arc::new(PostLandChecks::new(
        PostLandChecksAdapters {
            objects: harness.objects.clone(),
            derived: harness.derived.clone(),
            commits: harness.commits.clone(),
            holds: harness.holds.clone(),
            landings: losing.clone(),
            log: harness.log.clone(),
            directory: harness.directory.clone(),
            queue: harness.queue.clone(),
            planning: harness.planning.clone(),
            definitions: harness.definitions.clone(),
            owed: harness.owed.clone(),
            positions: harness.positions.clone(),
        },
        LandingAttempts::new(NonZeroU32::new(attempts).unwrap()),
    ));
    let service = JobsService::new(
        JobsAdapters {
            registry: harness.registry.clone(),
            queue: harness.queue.clone(),
            planning: harness.planning.clone(),
            cache_refs: harness.cache_refs.clone(),
            objects: harness.objects.clone(),
            incoming: harness.objects.clone(),
            holds: harness.holds.clone(),
            derived: harness.derived.clone(),
            log: harness.log.clone(),
            drafts: harness.drafts.clone(),
            authorisation: harness.authorisation.clone(),
            directory: harness.directory.clone(),
            principals: harness.principals.clone(),
        },
        checks,
        30,
    );
    let bot = harness.caller("bot").await;
    service
        .report(&bot, job, failed(), Produced::default(), 5)
        .await
}

#[tokio::test]
async fn a_revert_that_lost_the_compare_and_swap_is_tried_again() {
    let harness = Harness::start().await;
    let (repo, bad, job, losing) = setup(&harness, 2).await;

    report(&harness, &losing, job, 5).await.unwrap();

    let reverted = repo.main().await.unwrap();
    assert_ne!(reverted, bad);
    assert_eq!(losing.asked.load(Ordering::SeqCst), 3);
    assert_eq!(repo.read("a").await.as_deref(), Some("1\n"));
    let ada = harness.caller("ada").await;
    let jobs =
        app::port::driving::checks::Checks::jobs_of(&harness.checks(), &ada, repo.id, bad, 0)
            .await
            .unwrap();
    assert_eq!(jobs[0].revert, Some(Revert::Landed(reverted)));
}

#[tokio::test]
async fn a_revert_that_keeps_losing_the_compare_and_swap_is_given_up_after_its_attempts() {
    let harness = Harness::start().await;
    let (repo, bad, job, losing) = setup(&harness, u32::MAX).await;

    let error = report(&harness, &losing, job, 3).await.unwrap_err();

    assert!(
        matches!(
            error,
            JobsError::Revert(RevertError::Land(LandError::MainMoved { .. }))
        ),
        "{error:?}"
    );
    assert_eq!(losing.asked.load(Ordering::SeqCst), 3);
    assert_eq!(repo.main().await, Some(bad));
}

#[tokio::test]
async fn the_swaps_a_landing_lost_are_counted() {
    let harness = Harness::start().await;
    let (_repo, _bad, job, losing) = setup(&harness, 2).await;
    let recorder = PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    let _installed = metrics::set_default_local_recorder(&recorder);

    report(&harness, &losing, job, 5).await.unwrap();

    let text = handle.render();
    assert!(
        text.contains("codehub_landing_swaps_lost_total 2"),
        "{text}"
    );
}
