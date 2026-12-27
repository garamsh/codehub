//! A revert that loses the compare-and-swap on `main` is tried again, a bounded number of times.

#[cfg(test)]
pub mod common;

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use adapter_memory::MemoryChangesetLog;
use app::domain::checks::job::{JobResult, Outcome, Produced};
use app::domain::checks::revert::Revert;
use app::domain::ledger::changeset::Changeset;
use app::domain::ledger::proposal::ProposalName;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::path::Path;
use app::port::driven::checks::check_definitions::CheckDefinitions;
use app::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use app::port::driving::checks::jobs::{Jobs, JobsError};
use app::port::driving::checks::revert::RevertError;
use app::port::driving::workspaces::source_control::LandError;
use app::use_case::checks::jobs::{JobsAdapters, JobsService};
use app::use_case::checks::post_land_checks::{PostLandChecks, PostLandChecksAdapters};
use app::use_case::ledger::landing_attempts::LandingAttempts;
use common::Harness;
use metrics_exporter_prometheus::PrometheusBuilder;
use test_support::contract::runner_deployment::{
    RunnerDeployment, check, definitions, land, organisation, runner, text,
};
use test_support::contract::{Deployment, Repo};

/// A log that loses the compare-and-swap on `main` the first `losses` times it is asked, as if
/// another landing had moved `main` first, and counts the asks.
struct LosingLog {
    inner: Arc<MemoryChangesetLog>,
    losses: AtomicU32,
    asked: AtomicU32,
}

#[async_trait::async_trait]
impl ChangesetLog for LosingLog {
    async fn changesets(
        &self,
        repository: RepositoryId,
        after: Option<Address>,
        limit: usize,
    ) -> Result<Vec<(Address, Changeset)>, ChangesetLogError> {
        self.inner.changesets(repository, after, limit).await
    }

    async fn append(
        &self,
        repository: RepositoryId,
        changeset: Changeset,
    ) -> Result<Address, ChangesetLogError> {
        self.inner.append(repository, changeset).await
    }

    async fn get(
        &self,
        repository: RepositoryId,
        id: Address,
    ) -> Result<Changeset, ChangesetLogError> {
        self.inner.get(repository, id).await
    }

    async fn first_parent_chain(
        &self,
        repository: RepositoryId,
        head: Option<Address>,
        base: Option<Address>,
        limit: usize,
    ) -> Result<Option<Vec<Changeset>>, ChangesetLogError> {
        self.inner
            .first_parent_chain(repository, head, base, limit)
            .await
    }

    async fn read_ref(
        &self,
        repository: RepositoryId,
        name: Ref,
    ) -> Result<Option<Address>, ChangesetLogError> {
        self.inner.read_ref(repository, name).await
    }

    async fn compare_and_swap(
        &self,
        repository: RepositoryId,
        name: Ref,
        expected: Option<Address>,
        new: Address,
    ) -> Result<(), ChangesetLogError> {
        if name == Ref::Main {
            self.asked.fetch_add(1, Ordering::SeqCst);
            let lose = self
                .losses
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                    left.checked_sub(1)
                })
                .is_ok();
            if lose {
                return Err(ChangesetLogError::RefMoved { current: expected });
            }
        }
        self.inner
            .compare_and_swap(repository, name, expected, new)
            .await
    }

    async fn delete_ref(
        &self,
        repository: RepositoryId,
        name: Ref,
        expected: Address,
    ) -> Result<(), ChangesetLogError> {
        self.inner.delete_ref(repository, name, expected).await
    }

    async fn folder_refs(
        &self,
        repository: RepositoryId,
    ) -> Result<BTreeMap<Path, Address>, ChangesetLogError> {
        self.inner.folder_refs(repository).await
    }

    async fn proposal_refs(
        &self,
        repository: RepositoryId,
    ) -> Result<BTreeMap<ProposalName, Address>, ChangesetLogError> {
        self.inner.proposal_refs(repository).await
    }
}

fn failed() -> JobResult {
    JobResult {
        outcome: Outcome::Failed,
        exit_code: Some(1),
        output: Vec::new(),
    }
}

/// A repository whose latest changeset has a blocking check that a runner holds, and the log that
/// loses `losses` compare-and-swaps.
#[cfg(test)]
async fn setup(
    harness: &Harness,
    losses: u32,
) -> (
    Repo<'_, Harness>,
    Address,
    app::domain::checks::job::JobId,
    Arc<LosingLog>,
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
    let log = Arc::new(LosingLog {
        inner: harness.log.clone(),
        losses: AtomicU32::new(losses),
        asked: AtomicU32::new(0),
    });
    (repo, bad, job, log)
}

#[cfg(test)]
async fn report(
    harness: &Harness,
    log: &Arc<LosingLog>,
    job: app::domain::checks::job::JobId,
    attempts: u32,
) -> Result<(), JobsError> {
    let checks = Arc::new(PostLandChecks::new(
        PostLandChecksAdapters {
            objects: harness.objects.clone(),
            derived: harness.derived.clone(),
            commits: harness.commits.clone(),
            log: log.clone(),
            directory: harness.directory.clone(),
            queue: harness.queue.clone(),
            planning: harness.planning.clone(),
            definitions: harness.definitions.clone(),
            owed: harness.owed.clone(),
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
            log: log.clone(),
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
    let (repo, bad, job, log) = setup(&harness, 2).await;

    report(&harness, &log, job, 5).await.unwrap();

    let reverted = repo.main().await.unwrap();
    assert_ne!(reverted, bad);
    assert_eq!(log.asked.load(Ordering::SeqCst), 3);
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
    let (repo, bad, job, log) = setup(&harness, u32::MAX).await;

    let error = report(&harness, &log, job, 3).await.unwrap_err();

    assert!(
        matches!(
            error,
            JobsError::Revert(RevertError::Land(LandError::MainMoved { .. }))
        ),
        "{error:?}"
    );
    assert_eq!(log.asked.load(Ordering::SeqCst), 3);
    assert_eq!(repo.main().await, Some(bad));
}

#[tokio::test]
async fn the_swaps_a_landing_lost_are_counted() {
    let harness = Harness::start().await;
    let (_repo, _bad, job, log) = setup(&harness, 2).await;
    let recorder = PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    let _installed = metrics::set_default_local_recorder(&recorder);

    report(&harness, &log, job, 5).await.unwrap();

    let text = handle.render();
    assert!(
        text.contains("codehub_landing_swaps_lost_total 2"),
        "{text}"
    );
}
