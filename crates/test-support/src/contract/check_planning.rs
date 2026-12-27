//! The check planning port (issue #472): the jobs of a changeset recorded as waiting, each settled
//! once as queued, passed from the result cache or skipped, the result cache answering only a run
//! that passed, and one revert reserved and recorded per changeset.

use std::collections::{BTreeMap, BTreeSet};

use app::domain::checks::check::{CheckDefinition, CheckKey, Command, Timeout};
use app::domain::checks::job::{
    JobId, JobResult, JobState, NewJob, Outcome, Resolution, empty_output_tree,
};
use app::domain::checks::job_token::JobTokenHash;
use app::domain::checks::pool::RunnerStatement;
use app::domain::checks::revert::Revert;
use app::domain::ledger::changeset::Changeset;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::port::driven::checks::check_planning::{CheckPlanning, CheckPlanningError};
use app::port::driven::checks::job_queue::{JobQueue, Reporter};
use app::port::driven::checks::runner_registry::RunnerRegistry;
use app::port::driven::ledger::changeset_log::ChangesetLog;

use super::Deployment;
use super::runner_deployment::{LEASE, RunnerDeployment, organisation, runner};

/// A number no scenario's job is given.
const UNKNOWN: JobId = JobId::new(1_000_000);

/// A changeset of `repository`, appended with `message`, so that changesets of one repository
/// differ.
pub(crate) async fn changeset<H: Deployment>(
    harness: &H,
    repository: RepositoryId,
    message: &str,
) -> Address {
    harness
        .log()
        .append(
            repository,
            Changeset {
                parents: Vec::new(),
                author: "ada".to_owned(),
                timestamp: 0,
                message: message.to_owned(),
                changes: BTreeMap::new(),
            },
        )
        .await
        .unwrap()
}

/// A repository of the organisation `acme`, with one changeset in it.
pub(crate) async fn planned<H: Deployment>(harness: &H) -> (RepositoryId, Address) {
    let ada = harness.caller("ada").await;
    let repository = harness.repository(&ada, "acme").await.id;
    (repository, changeset(harness, repository, "checks").await)
}

/// The job of the blocking check `name` of `changeset` in `repository` of `acme`, which needs
/// nothing.
pub(crate) fn job(repository: RepositoryId, changeset: Address, name: &str) -> NewJob {
    NewJob {
        organisation: organisation("acme"),
        repository,
        changeset,
        check: CheckDefinition::new(
            name.parse().unwrap(),
            Command::new("run").unwrap(),
            BTreeSet::new(),
            true,
            Timeout::new(600).unwrap(),
        ),
    }
}

/// The key of `job`'s check, which needs nothing.
pub(crate) fn key(job: &NewJob) -> CheckKey {
    CheckKey::new(&job.check, &[], &[])
}

/// A check recorded again in its changeset keeps its first job, waiting, and its number; numbers
/// grow in the order recorded.
pub async fn a_check_recorded_twice_in_a_changeset_keeps_its_first_job<H: Deployment>() {
    let harness = H::start().await;
    let (repository, landed) = planned(&harness).await;
    let planning = harness.planning();

    let first = planning
        .queue(vec![
            job(repository, landed, "unit"),
            job(repository, landed, "lint"),
        ])
        .await
        .unwrap();
    let again = planning
        .queue(vec![job(repository, landed, "unit")])
        .await
        .unwrap();

    assert!(first[0] < first[1], "{first:?}");
    assert_eq!(again, [first[0]]);
    let jobs = planning.of_changeset(repository, landed).await.unwrap();
    assert_eq!(jobs.iter().map(|job| job.id).collect::<Vec<_>>(), first);
    assert!(jobs.iter().all(|job| job.state == JobState::Waiting));
}

/// A waiting job is settled once, as queued under its key, as passed from the cache with an
/// output tree, or as skipped; a settled one is left as it is, and an unknown one is not found.
pub async fn only_a_waiting_job_is_resolved<H: Deployment>() {
    let harness = H::start().await;
    let (repository, landed) = planned(&harness).await;
    let planning = harness.planning();
    let (unit, lint, docs) = (
        job(repository, landed, "unit"),
        job(repository, landed, "lint"),
        job(repository, landed, "docs"),
    );
    let (unit_key, lint_key) = (key(&unit), key(&lint));
    let ids = planning.queue(vec![unit, lint, docs]).await.unwrap();
    let tree = Address::of(b"the tree of the run that passed");

    assert!(
        planning
            .resolve(ids[0], Resolution::Queue { key: unit_key })
            .await
            .unwrap()
    );
    let cached = Resolution::Cache {
        key: lint_key,
        output_tree: tree,
    };
    assert!(planning.resolve(ids[1], cached).await.unwrap());
    assert!(planning.resolve(ids[2], Resolution::Skip).await.unwrap());
    assert!(!planning.resolve(ids[0], Resolution::Skip).await.unwrap());

    let jobs = planning.of_changeset(repository, landed).await.unwrap();
    let times: Vec<_> = jobs
        .iter()
        .map(|job| {
            let times = job.times;
            (
                times.queued_at.is_some(),
                times.started_at.is_some(),
                times.ended_at.is_some(),
            )
        })
        .collect();
    assert_eq!(
        times,
        [
            (true, false, false),
            (false, false, true),
            (false, false, true)
        ]
    );
    assert_eq!(jobs[0].state, JobState::Queued);
    assert_eq!(jobs[0].key, Some(unit_key));
    assert_eq!(jobs[1].state, JobState::Cached);
    assert_eq!(jobs[1].key, Some(lint_key));
    assert_eq!(jobs[1].output_tree, Some(tree));
    assert_eq!(jobs[2].state, JobState::Skipped);
    assert_eq!(
        planning.resolve(UNKNOWN, Resolution::Skip).await,
        Err(CheckPlanningError::NotFound(UNKNOWN))
    );
}

/// The result cache answers a key with the output tree of the run in that repository that passed
/// with it, once the job queue has ended it; a result taken from the cache, a job not yet ended
/// and another repository answer nothing.
pub async fn the_result_cache_answers_only_a_run_that_passed<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let (repository, landed) = planned(&harness).await;
    let other = harness.repository(&ada, "globex").await.id;
    let planning = harness.planning();
    let (unit, lint) = (
        job(repository, landed, "unit"),
        job(repository, landed, "lint"),
    );
    let (unit_key, lint_key) = (key(&unit), key(&lint));
    let ids = planning.queue(vec![unit, lint]).await.unwrap();
    planning
        .resolve(ids[0], Resolution::Queue { key: unit_key })
        .await
        .unwrap();
    let cached = Resolution::Cache {
        key: lint_key,
        output_tree: Address::of(b"taken from the cache"),
    };
    planning.resolve(ids[1], cached).await.unwrap();
    assert_eq!(
        planning.passed_with_key(repository, unit_key).await,
        Ok(None)
    );

    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let held: Vec<_> = harness
        .registry()
        .of_principal(bot.principal().id())
        .await
        .unwrap()
        .iter()
        .map(|registration| registration.id)
        .collect();
    let queue = harness.queue();
    let claimed = queue
        .claim(
            &held,
            &RunnerStatement::default(),
            0,
            LEASE,
            JobTokenHash::new([0; 32]),
        )
        .await
        .unwrap()
        .unwrap();
    let passed = JobResult {
        outcome: Outcome::Passed,
        exit_code: Some(0),
        output: Vec::new(),
    };
    let tree = empty_output_tree();
    queue
        .complete(claimed.id, &held, passed, tree, Reporter::Runner)
        .await
        .unwrap();

    assert_eq!(
        planning.passed_with_key(repository, unit_key).await,
        Ok(Some(tree))
    );
    assert_eq!(
        planning.passed_with_key(repository, lint_key).await,
        Ok(None)
    );
    assert_eq!(planning.passed_with_key(other, unit_key).await, Ok(None));
}

/// A check recorded as failed without running is a failed job with what it says; recorded again,
/// as failed or as waiting, it keeps that job unchanged.
pub async fn a_check_recorded_as_failed_keeps_the_job_it_has<H: Deployment>() {
    let harness = H::start().await;
    let (repository, landed) = planned(&harness).await;
    let planning = harness.planning();

    let failed = planning
        .record_failed(job(repository, landed, "unit"), b"unreadable".to_vec())
        .await
        .unwrap();
    let again = planning
        .record_failed(job(repository, landed, "unit"), b"other".to_vec())
        .await
        .unwrap();
    let queued = planning
        .queue(vec![job(repository, landed, "unit")])
        .await
        .unwrap();

    assert_eq!(failed.state, JobState::Failed);
    assert_eq!(failed.output, b"unreadable");
    assert!(failed.times.ended_at.is_some(), "{:?}", failed.times);
    assert_eq!(again, failed);
    assert_eq!(queued, [failed.id]);
    assert_eq!(
        planning.of_changeset(repository, landed).await.unwrap(),
        [failed]
    );
}

/// Of the jobs of one changeset only the first to ask reserves its revert, and a reservation is
/// never given again; another changeset's job reserves its own, and an unknown job is not found.
pub async fn one_job_of_a_changeset_reserves_its_revert<H: Deployment>() {
    let harness = H::start().await;
    let (repository, landed) = planned(&harness).await;
    let later = changeset(&harness, repository, "later").await;
    let planning = harness.planning();
    let ids = planning
        .queue(vec![
            job(repository, landed, "unit"),
            job(repository, landed, "lint"),
            job(repository, later, "unit"),
        ])
        .await
        .unwrap();

    assert_eq!(planning.reserve_revert(ids[0]).await, Ok(true));
    assert_eq!(planning.reserve_revert(ids[1]).await, Ok(false));
    assert_eq!(planning.reserve_revert(ids[0]).await, Ok(false));
    assert_eq!(planning.reserve_revert(ids[2]).await, Ok(true));
    assert_eq!(
        planning.reserve_revert(UNKNOWN).await,
        Err(CheckPlanningError::NotFound(UNKNOWN))
    );
}

/// A revert is recorded with its job, a later record replacing the earlier, and an unknown job is
/// not found.
pub async fn a_later_revert_record_replaces_the_earlier<H: Deployment>() {
    let harness = H::start().await;
    let (repository, landed) = planned(&harness).await;
    let planning = harness.planning();
    let ids = planning
        .queue(vec![job(repository, landed, "unit")])
        .await
        .unwrap();
    let failed = Revert::Failed {
        reason: "the log is down".to_owned(),
    };
    let reverted = Revert::Landed(Address::of(b"the revert"));

    let first = planning
        .record_revert(ids[0], failed.clone())
        .await
        .unwrap();
    let second = planning
        .record_revert(ids[0], reverted.clone())
        .await
        .unwrap();

    assert_eq!(first.revert, Some(failed));
    assert_eq!(second.revert, Some(reverted.clone()));
    assert_eq!(
        planning.of_changeset(repository, landed).await.unwrap()[0].revert,
        Some(reverted.clone())
    );
    assert_eq!(
        planning.record_revert(UNKNOWN, reverted).await,
        Err(CheckPlanningError::NotFound(UNKNOWN))
    );
}

/// The jobs of a changeset are its own, oldest first.
pub async fn the_jobs_of_a_changeset_are_its_own_oldest_first<H: Deployment>() {
    let harness = H::start().await;
    let (repository, landed) = planned(&harness).await;
    let later = changeset(&harness, repository, "later").await;
    let planning = harness.planning();
    let ids = planning
        .queue(vec![
            job(repository, landed, "unit"),
            job(repository, later, "unit"),
            job(repository, landed, "lint"),
        ])
        .await
        .unwrap();

    let of = |changeset| async move {
        planning
            .of_changeset(repository, changeset)
            .await
            .unwrap()
            .iter()
            .map(|job| job.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(of(landed).await, [ids[0], ids[2]]);
    assert_eq!(of(later).await, [ids[1]]);
    assert_eq!(of(Address::of(b"no changeset")).await, []);
}
