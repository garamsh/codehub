//! The backlog: how much work waits, and for how long (ADR 0056).

use std::fmt;

use crate::domain::checks::pool::PoolName;
use crate::domain::organisation::name::OrganisationName;

/// What waits in one queue.
#[derive(Clone, PartialEq, Debug)]
pub struct QueueBacklog {
    /// `job` for a check job, `run` for a run.
    pub kind: &'static str,
    /// The labels a runner needs to take it, joined by commas in order.
    pub labels: String,
    /// How many are queued.
    pub depth: u64,
    /// How many seconds the longest-waiting one has been queued.
    pub oldest_age_seconds: f64,
}

/// What one runner pool would take and what its runners hold (ADR 0080).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PoolBacklog {
    /// The organisation the pool belongs to.
    pub organisation: OrganisationName,
    /// The pool's name, unique in its organisation.
    pub pool: PoolName,
    /// The queued check jobs and runs a runner of the pool may claim: the pool admits the job's
    /// repository and kind, and one of its registrations offers every label the job asks for.
    pub queued: u64,
    /// The check jobs and runs a runner of the pool holds.
    pub held: u64,
}

/// What waits now.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct BacklogReading {
    /// The queued jobs and runs, one entry per kind and label set that has any.
    pub queues: Vec<QueueBacklog>,
    /// Every runner pool, with nothing queued for it or held by it or not.
    pub pools: Vec<PoolBacklog>,
    /// The repository changes the directory outbox has not yet delivered.
    pub outbox_pending: u64,
}

/// Reads the backlog.
#[async_trait::async_trait]
pub trait Backlog: Send + Sync {
    /// What waits now.
    ///
    /// # Errors
    ///
    /// [`BacklogError`] where the backlog could not be read.
    async fn read(&self) -> Result<BacklogReading, BacklogError>;
}

/// Why the backlog could not be read.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct BacklogError(pub String);

impl fmt::Display for BacklogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "reading the backlog failed: {}", self.0)
    }
}

impl std::error::Error for BacklogError {}
