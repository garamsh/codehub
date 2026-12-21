//! What running a job gives: how its command ended, its output and the files it left, and the
//! stop request that ends it early.

use std::fmt;

use tokio::sync::watch;

use crate::job::{Produced, RunOutcome, StopReason};

/// How the job's command ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum End {
    /// The command exited with this code.
    Exited(i32),
    /// The signal of this number ended the command.
    Signalled(u8),
    /// The driver stopped the command because it was told to.
    Stopped(StopReason),
}

/// How many of a job's objects the agent downloaded and how many it took from the cache.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct ObjectCounts {
    /// Objects fetched from the server.
    pub downloaded: usize,
    /// Objects copied from the cache.
    pub cached: usize,
}

/// What running a job produced.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Execution {
    /// How the command ended.
    pub end: End,
    /// The end of the command's combined output.
    pub output: String,
    /// The files the command left under the outputs and caches; none unless it exited 0, or, for a
    /// run, exited with any code.
    pub produced: Produced,
    /// The objects the job's files took, where the driver counts them.
    pub objects: Option<ObjectCounts>,
    /// What a run's command left; none unless the job is a run and its command ended with an
    /// exit code.
    pub run: Option<RunOutcome>,
}

/// Why a driver could not run the job's command.
#[derive(Debug)]
pub enum ExecutorError {
    /// The job's directory could not be made or removed.
    Directory(std::io::Error),
    /// A file could not be fetched or written.
    Download {
        /// The file's path.
        path: String,
        /// What went wrong.
        reason: String,
    },
    /// A file's bytes do not hash to its address.
    Mismatch {
        /// The file's path.
        path: String,
    },
    /// The command could not be started.
    Spawn(std::io::Error),
    /// A file the command left under an output or a cache could not be read.
    Collect {
        /// The file's path.
        path: String,
        /// What went wrong.
        reason: String,
    },
}

impl fmt::Display for ExecutorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Directory(error) => write!(f, "the job's directory failed: {error}"),
            Self::Download { path, reason } => write!(f, "fetching {path} failed: {reason}"),
            Self::Mismatch { path } => {
                write!(f, "the bytes of {path} do not match its address")
            }
            Self::Spawn(error) => write!(f, "starting the command failed: {error}"),
            Self::Collect { path, reason } => {
                write!(
                    f,
                    "reading {path}, which the command left, failed: {reason}"
                )
            }
        }
    }
}

impl std::error::Error for ExecutorError {}

/// The sending half of a stop request.
pub struct StopSignal(watch::Sender<Option<StopReason>>);

impl StopSignal {
    /// Asks the executor to stop the job, for `reason`.
    pub fn send(&self, reason: StopReason) {
        self.0.send_replace(Some(reason));
    }
}

/// The receiving half of a stop request, which an executor watches while it runs a job.
#[derive(Clone)]
pub struct Stop(watch::Receiver<Option<StopReason>>);

impl Stop {
    /// A signal and the request it sends.
    #[must_use]
    pub fn channel() -> (StopSignal, Self) {
        let (sender, receiver) = watch::channel(None);
        (StopSignal(sender), Self(receiver))
    }

    /// Waits until a stop is requested, and returns why. Where the signal is dropped without
    /// one, never returns.
    pub async fn requested(&mut self) -> StopReason {
        loop {
            if let Some(reason) = *self.0.borrow_and_update() {
                return reason;
            }
            if self.0.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
}
