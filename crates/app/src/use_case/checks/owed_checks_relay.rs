//! Queues the checks a landing still owes (ADR 0076).
//!
//! A landing queues its checks and deletes its entry itself. An entry older than the grace is one
//! whose landing did not get that far, and this relay queues its checks and deletes it. An entry
//! whose checks cannot be queued stays, is logged, and is tried again once its claim lapses.

use std::sync::Arc;
use std::time::Duration;

use crate::port::driven::checks::owed_checks::OwedChecks;
use crate::use_case::checks::post_land_checks::{PostLandChecks, PostLandChecksAdapters};
use crate::use_case::environment::BackgroundEnvironment;
use crate::use_case::ledger::landing_attempts::LandingAttempts;
use crate::use_case::organisation::relay::IDLE_WAIT;

/// How long a claim on an entry lasts, and so how long a failed entry waits to be tried again.
pub const LEASE: Duration = Duration::from_secs(60);

/// How one pass over the entries ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pass {
    /// No entry was due.
    Idle,
    /// The entries could not be claimed from.
    Unavailable,
    /// The checks of one entry are queued.
    Queued,
    /// The checks of one entry were not queued.
    Failed,
}

/// Queues the checks of the entries landings left behind.
pub struct OwedChecksRelay<E> {
    owed: Arc<dyn OwedChecks>,
    checks: PostLandChecks,
    environment: Arc<E>,
    grace: Duration,
}

/// `duration` in whole seconds, as the entries count them.
fn seconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

impl<E> OwedChecksRelay<E>
where
    E: BackgroundEnvironment + Send + Sync,
{
    /// A relay that queues, through post-land checks over `adapters` and `attempts`, the entries
    /// written `grace` ago or earlier.
    pub fn new(
        adapters: PostLandChecksAdapters,
        attempts: LandingAttempts,
        environment: Arc<E>,
        grace: Duration,
    ) -> Self {
        Self {
            owed: Arc::clone(&adapters.owed),
            checks: PostLandChecks::new(adapters, attempts),
            environment,
            grace,
        }
    }

    /// Queues the checks of due entries until the future is dropped.
    pub async fn run(&self) {
        loop {
            match self.pass().await {
                Pass::Idle | Pass::Unavailable => self.environment.sleep(IDLE_WAIT).await,
                Pass::Queued | Pass::Failed => {}
            }
        }
    }

    /// Claims the oldest due entry and queues its checks. A revert they lead to takes the time of
    /// this pass.
    pub async fn pass(&self) -> Pass {
        let now = self.environment.now();
        let due = now.saturating_sub(seconds(self.grace));
        let entry = match self.owed.claim(now, due, seconds(LEASE)).await {
            Ok(Some(entry)) => entry,
            Ok(None) => return Pass::Idle,
            Err(error) => {
                self.environment.log(&format!("{error}"));
                return Pass::Unavailable;
            }
        };
        match self.checks.queue_owed(entry, now).await {
            Ok(()) => Pass::Queued,
            Err(error) => {
                self.environment.log(&format!(
                    "repository {}: the checks of changeset {} were not queued: {error}",
                    entry.repository, entry.changeset
                ));
                Pass::Failed
            }
        }
    }
}
