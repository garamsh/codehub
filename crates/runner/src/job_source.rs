//! The job source port: the runner's conversation with a server about jobs.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;

/// Names a job on the server.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct JobId(u64);

impl JobId {
    /// The job the server numbers `value`.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// The server's number.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Whether a job is a check's or a run's, with what names it in the runner's log.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum JobKind {
    /// A check of a changeset.
    Check {
        /// The check's name.
        check: String,
        /// The changeset's address.
        changeset: String,
    },
    /// A run of a workspace.
    Run {
        /// The workspace's draft.
        draft: String,
    },
}

/// A job a claim handed to the runner: what the runner needs to start the job's agent and keep
/// the job alive. The agent learns the rest from the job API.
#[derive(Clone, PartialEq, Eq)]
pub struct Job {
    /// Names the job.
    pub id: JobId,
    /// The job token of the claim, for the job's environment alone.
    pub token: String,
    /// How often the runner heartbeats.
    pub heartbeat_interval: Duration,
    /// How long the job may run before the server ends it as timed out.
    pub timeout: Duration,
    /// The organisation the job belongs to.
    pub organisation: String,
    /// The repository's number.
    pub repository: u64,
    /// A check's or a run's.
    pub kind: JobKind,
}

impl fmt::Debug for Job {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Job")
            .field("id", &self.id)
            .field("token", &"<hidden>")
            .field("heartbeat_interval", &self.heartbeat_interval)
            .field("timeout", &self.timeout)
            .field("organisation", &self.organisation)
            .field("repository", &self.repository)
            .field("kind", &self.kind)
            .finish()
    }
}

/// Why the server asks the runner to stop a job.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StopReason {
    /// An administrator cancelled the job.
    Cancelled,
    /// The job ran past its timeout.
    TimedOut,
}

/// The server's answer to a heartbeat.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Heartbeat {
    /// Keep running.
    Continue,
    /// Stop the job, and say why when reporting.
    Stop(StopReason),
    /// The job's agent reported it: remove its environment and report nothing.
    Ended,
}

/// How a job ended, where the runner and not the job's agent reports it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    /// The environment ended without the agent reporting, or could not be started.
    Failed,
    /// The runner stopped the job because it ran too long.
    TimedOut,
    /// The runner stopped the job because it was cancelled.
    Cancelled,
}

/// What a runner reports when a job ends without its agent's report.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Report {
    /// How the job ended.
    pub status: Status,
    /// Why, for the job's output.
    pub output: String,
}

/// Why a conversation with the server failed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SourceError {
    /// No token could be obtained.
    Token(String),
    /// The server could not be reached or its answer could not be read.
    Transport(String),
    /// The server does not hold the job for this runner.
    NotHeld,
    /// The server answered with this status.
    Status(u16),
    /// The server's answer is not what the API says.
    Malformed(String),
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Token(reason) => write!(f, "no token: {reason}"),
            Self::Transport(reason) => write!(f, "the server did not answer: {reason}"),
            Self::NotHeld => f.write_str("the server does not hold the job for this runner"),
            Self::Status(status) => write!(f, "the server answered {status}"),
            Self::Malformed(reason) => write!(f, "the server's answer is malformed: {reason}"),
        }
    }
}

impl std::error::Error for SourceError {}

/// The claim, heartbeat, report and release conversation with a server.
#[async_trait]
pub trait JobSource: Send + Sync {
    /// Waits for the server to hand out a job; `None` where it held the request and had none.
    ///
    /// # Errors
    ///
    /// A [`SourceError`] where the conversation failed.
    async fn claim(&self) -> Result<Option<Job>, SourceError>;

    /// Tells the server `job` is still running, and returns whether to go on.
    ///
    /// # Errors
    ///
    /// A [`SourceError`] where the conversation failed; [`SourceError::NotHeld`] where the
    /// server no longer holds the job for this runner.
    async fn heartbeat(&self, job: JobId) -> Result<Heartbeat, SourceError>;

    /// Reports how `job` ended where its agent did not, which ends it on the server.
    ///
    /// # Errors
    ///
    /// A [`SourceError`] where the conversation failed.
    async fn report(&self, job: &Job, report: &Report) -> Result<(), SourceError>;

    /// Gives `job` back without an end, so that the server hands it out again (ADR 0080).
    ///
    /// # Errors
    ///
    /// A [`SourceError`] where the conversation failed; [`SourceError::NotHeld`] where the
    /// server no longer holds the job for this runner.
    async fn release(&self, job: JobId) -> Result<(), SourceError>;

    /// Which of `jobs` some runner of this runner's organisations still holds, for the sweep
    /// (ADR 0080).
    ///
    /// # Errors
    ///
    /// A [`SourceError`] where the conversation failed.
    async fn held(&self, jobs: &[JobId]) -> Result<Vec<JobId>, SourceError>;
}
