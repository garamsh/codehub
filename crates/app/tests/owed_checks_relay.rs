//! The owed-checks relay (ADR 0076) through its interface: what a landing left unqueued is
//! queued, once, and what a landing queued itself is left alone.

#[cfg(test)]
pub mod common;

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use app::domain::store::address::Address;
use app::port::driven::checks::check_definitions::CheckDefinitions;
use app::port::driven::checks::check_planning::CheckPlanning;
use app::port::driven::checks::owed_checks::OwedCheck;
use app::port::driving::workspaces::source_control::{Landing, SourceControl};
use app::use_case::checks::owed_checks_relay::{OwedChecksRelay, Pass};
use app::use_case::checks::post_land_checks::PostLandChecks;
use app::use_case::environment::BackgroundEnvironment;
use app::use_case::ledger::landing_attempts::LandingAttempts;
use common::Harness;
use test_support::contract::runner_deployment::{
    RunnerDeployment, check, definitions, land_checks, text,
};
use test_support::contract::{Deployment, Repo, draft};

/// The grace of the relays here.
const GRACE: Duration = Duration::from_secs(60);

/// A process whose clock is `ahead` seconds past the system's, which the entries are written by.
struct Ahead(i64);

#[cfg(test)]
impl BackgroundEnvironment for Ahead {
    fn now(&self) -> i64 {
        let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        i64::try_from(since.as_secs()).unwrap() + self.0
    }

    fn monotonic(&self) -> Duration {
        Duration::ZERO
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send {
        tokio::time::sleep(duration)
    }

    fn log(&self, _line: &str) {}
}

#[cfg(test)]
fn relay(harness: &Harness, ahead: i64) -> OwedChecksRelay<Ahead> {
    OwedChecksRelay::new(
        harness.assembly().post_land_checks_adapters(),
        LandingAttempts::default(),
        Arc::new(Ahead(ahead)),
        GRACE,
    )
}

/// Lands a changeset defining one check through source control that queues nothing, as a server
/// that stops after the swap does.
#[cfg(test)]
async fn landed_without_queuing(harness: &Harness, repo: &Repo<'_, Harness>) -> Address {
    let ada = harness.caller("ada").await;
    let specs = [check("unit")];
    let body = text(&specs);
    harness.teach(&body, Ok(definitions(&specs)));
    let file = harness.definitions().file().to_string();
    let name = draft("checks");
    repo.stage(&ada, &name, &[(&file, &body)]).await;
    let landing = Landing {
        message: "checks".to_owned(),
        timestamp: 0,
    };
    harness
        .source_control()
        .land(&ada, repo.id, &name, landing)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_relay_queues_what_a_landing_left_unqueued_once_the_grace_has_passed() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let landed = landed_without_queuing(&harness, &repo).await;

    assert_eq!(relay(&harness, 0).pass().await, Pass::Idle);
    assert_eq!(relay(&harness, 120).pass().await, Pass::Queued);
    assert_eq!(relay(&harness, 600).pass().await, Pass::Idle);

    let queued = harness
        .planning
        .of_changeset(repo.id, landed)
        .await
        .unwrap();
    assert_eq!(queued.len(), 1);
}

#[tokio::test]
async fn queuing_a_changesets_checks_twice_creates_no_further_job() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let landed = landed_without_queuing(&harness, &repo).await;
    let checks = PostLandChecks::new(
        harness.assembly().post_land_checks_adapters(),
        LandingAttempts::default(),
    );
    let owed = OwedCheck {
        repository: repo.id,
        changeset: landed,
    };

    checks.queue_owed(owed, 0).await.unwrap();
    let first = harness
        .planning
        .of_changeset(repo.id, landed)
        .await
        .unwrap();
    checks.queue_owed(owed, 1).await.unwrap();

    let second = harness
        .planning
        .of_changeset(repo.id, landed)
        .await
        .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(second, first);
}

#[tokio::test]
async fn an_entry_the_landing_deleted_is_not_queued_again() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;

    land_checks(&repo, &ada, "checks", &[check("unit")]).await;

    assert_eq!(relay(&harness, 600).pass().await, Pass::Idle);
}
