//! The job queue port (issue #472): a job the check planning queued is claimed by one runner at a
//! time, leased, given back and held back, and ended with its result, which the planning then
//! reads.

use app::domain::checks::job::JobTimes;
use app::domain::checks::job::{
    Heartbeat, JobResult, JobState, Outcome, Resolution, empty_output_tree, release_wait,
};
use app::domain::checks::job_token::JobTokenHash;
use app::domain::checks::pool::RunnerStatement;
use app::domain::checks::runner::RegistrationId;
use app::port::driven::checks::check_planning::CheckPlanning;
use app::port::driven::checks::job_queue::{JobQueue, JobQueueError, Reporter};
use app::port::driven::checks::runner_registry::RunnerRegistry;

use super::check_planning::{job, key, planned};
use super::runner_deployment::{LEASE, RunnerDeployment, organisation, runner};

/// The registrations of a runner of `acme` that `harness` registers.
async fn registered<H: RunnerDeployment>(harness: &H) -> Vec<RegistrationId> {
    let ada = harness.caller("ada").await;
    let bot = runner(harness, &ada, &organisation("acme"), "bot", &[]).await;
    harness
        .registry()
        .of_principal(bot.principal().id())
        .await
        .unwrap()
        .iter()
        .map(|registration| registration.id)
        .collect()
}

/// A queued job is handed to one claim, held for the lease from the claim and extended by a
/// heartbeat; given back, it is claimed again only once its wait has passed, and ended, it is
/// what the check planning reads.
pub async fn a_queued_job_is_claimed_leased_given_back_and_ended<H: RunnerDeployment>() {
    let harness = H::start().await;
    let (repository, landed) = planned(&harness).await;
    let unit = job(repository, landed, "unit");
    let unit_key = key(&unit);
    let planning = harness.planning();
    let ids = planning.queue(vec![unit]).await.unwrap();
    let waiting = planning.of_changeset(repository, landed).await.unwrap();
    assert_eq!(waiting[0].times, JobTimes::default());
    planning
        .resolve(ids[0], Resolution::Queue { key: unit_key })
        .await
        .unwrap();
    let queued = planning.of_changeset(repository, landed).await.unwrap()[0].times;
    assert!(queued.queued_at.is_some(), "{queued:?}");
    assert_eq!((queued.started_at, queued.ended_at), (None, None));
    let held = registered(&harness).await;
    let queue = harness.queue();
    let statement = RunnerStatement::default();
    let token = JobTokenHash::new([0; 32]);

    let claimed = queue
        .claim(&held, &statement, 0, LEASE, token)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, ids[0]);
    assert!(
        claimed.times.started_at >= queued.queued_at,
        "{:?}",
        claimed.times
    );
    assert_eq!(claimed.times.queued_at, queued.queued_at);
    assert_eq!(claimed.times.ended_at, None);
    assert!(matches!(
        claimed.state,
        JobState::Running { lease_expires_at, .. } if lease_expires_at == LEASE
    ));
    assert_eq!(
        queue.claim(&held, &statement, 0, LEASE, token).await,
        Ok(None)
    );
    assert_eq!(
        queue.heartbeat(claimed.id, &held, 10, LEASE).await,
        Ok(Heartbeat::Continue)
    );
    assert!(matches!(
        queue.running(claimed.id, &held).await.unwrap().state,
        JobState::Running { lease_expires_at, .. } if lease_expires_at == 10 + LEASE
    ));

    queue.release(claimed.id, &held, 10).await.unwrap();
    let given_back = planning.of_changeset(repository, landed).await.unwrap()[0].times;
    assert!(given_back.queued_at >= queued.queued_at, "{given_back:?}");
    assert_eq!((given_back.started_at, given_back.ended_at), (None, None));
    let back = 10 + release_wait(1);
    assert_eq!(
        queue.claim(&held, &statement, back - 1, LEASE, token).await,
        Ok(None)
    );
    let again = queue
        .claim(&held, &statement, back, LEASE, token)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.id, claimed.id);

    let passed = JobResult {
        outcome: Outcome::Passed,
        exit_code: Some(0),
        output: b"ok".to_vec(),
    };
    let ended = queue
        .complete(
            again.id,
            &held,
            passed,
            empty_output_tree(),
            Reporter::Runner,
        )
        .await
        .unwrap();
    assert_eq!(ended.state, JobState::Passed);
    assert_eq!(ended.times.started_at, again.times.started_at);
    assert!(
        ended.times.ended_at >= ended.times.started_at && ended.times.started_at.is_some(),
        "{:?}",
        ended.times
    );
    assert_eq!(
        queue.running(again.id, &held).await,
        Err(JobQueueError::NotFound(again.id))
    );
    assert_eq!(
        planning.of_changeset(repository, landed).await.unwrap(),
        [ended]
    );
}

/// A job the check planning has not queued yet, waiting for the checks it needs, is claimed by
/// nobody.
pub async fn a_waiting_job_is_claimed_by_nobody<H: RunnerDeployment>() {
    let harness = H::start().await;
    let (repository, landed) = planned(&harness).await;
    harness
        .planning()
        .queue(vec![job(repository, landed, "unit")])
        .await
        .unwrap();
    let held = registered(&harness).await;

    let claimed = harness
        .queue()
        .claim(
            &held,
            &RunnerStatement::default(),
            0,
            LEASE,
            JobTokenHash::new([0; 32]),
        )
        .await;

    assert_eq!(claimed, Ok(None));
}
