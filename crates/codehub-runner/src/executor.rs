//! The executor driver port: starts one job in an environment the driver builds, and waits for,
//! stops, removes and lists those environments (ADR 0077, ADR 0080).

use std::fmt;
use std::future::Future;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::job_source::{Job, JobId, Produced, RunOutcome, StopReason};

/// How the job's command ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum End {
    /// The command exited with this code.
    Exited(i32),
    /// A signal ended the command.
    Signalled,
    /// The driver stopped the command because it was told to.
    Stopped(StopReason),
}

/// How many of a job's objects the runner downloaded and how many it took from the cache.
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
    /// The description of the job is larger than the orchestrator holds.
    DescriptionTooLarge {
        /// The description's size, with its key, in bytes.
        size: usize,
        /// The most the orchestrator holds, in bytes.
        limit: usize,
    },
    /// The orchestrator could not be reached or refused a request.
    Orchestrator(String),
    /// The job ended on the orchestrator without posting a result.
    NoResult {
        /// The phase it ended in.
        phase: String,
        /// The reason the orchestrator gave, where it gave one.
        reason: Option<String>,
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
            Self::DescriptionTooLarge { size, limit } => write!(
                f,
                "the job's description is {size} bytes, over the {limit} the orchestrator holds"
            ),
            Self::Orchestrator(reason) => write!(f, "the orchestrator failed: {reason}"),
            Self::NoResult { phase, reason } => {
                write!(f, "the job ended {phase} without a result")?;
                match reason {
                    Some(reason) => write!(f, ": {reason}"),
                    None => Ok(()),
                }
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

/// The receiving half of a stop request, which a driver watches while it runs a job.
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

/// What separates a job's command from the runner.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Isolation {
    /// The command is a process beside the runner.
    None,
    /// The command runs in a container.
    Container,
    /// The command runs in a virtual machine.
    Vm,
}

/// The environment of one job, as the driver that started it holds it. Dropping it abandons the
/// wait; [`Executor::remove`] removes the environment.
#[async_trait]
pub trait Environment: Send {
    /// Waits for the environment to end, and returns what the job's command left. Cancel safe: a
    /// dropped wait loses nothing, and the next one returns it.
    ///
    /// # Errors
    ///
    /// An [`ExecutorError`] where the environment ended without the command's result.
    async fn wait(&mut self) -> Result<Execution, ExecutorError>;

    /// Asks the command to end, for `reason`; [`wait`](Self::wait) then returns
    /// [`End::Stopped`].
    async fn stop(&mut self, reason: StopReason);
}

/// How long a driver's environment may take to start, unless the driver says otherwise.
pub const START_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Runs jobs' commands with the changeset's files present, each job in an environment of its own.
#[async_trait]
pub trait Executor: Send + Sync {
    /// What separates the command from the runner. Under [`Isolation::None`] the runner is all
    /// that speaks for a job, and [`list`](Self::list) finds nothing to sweep.
    fn isolation(&self) -> Isolation;

    /// How long [`start`](Self::start) may take before the runner gives the job back.
    fn start_timeout(&self) -> Duration {
        START_TIMEOUT
    }

    /// Builds the environment for `job` and starts its command. A dropped call leaves at most
    /// what [`remove`](Self::remove) removes.
    ///
    /// # Errors
    ///
    /// An [`ExecutorError`] where the environment could not be built.
    async fn start(&self, job: &Job) -> Result<Box<dyn Environment>, ExecutorError>;

    /// Removes what is left of `job`'s environment; nothing left is a success.
    ///
    /// # Errors
    ///
    /// An [`ExecutorError`] where it could not be removed.
    async fn remove(&self, job: JobId) -> Result<(), ExecutorError>;

    /// The jobs whose environments exist under this runner's pool.
    ///
    /// # Errors
    ///
    /// An [`ExecutorError`] where they could not be listed.
    async fn list(&self) -> Result<Vec<JobId>, ExecutorError>;

    /// Starts `job`'s environment, waits for it to end and removes it. Where `stop` requests one,
    /// ends the command and returns [`End::Stopped`].
    ///
    /// # Errors
    ///
    /// An [`ExecutorError`] where the environment could not be built or the command not started.
    async fn run(&self, job: &Job, mut stop: Stop) -> Result<Execution, ExecutorError> {
        let mut environment = self.start(job).await?;
        let early = tokio::select! {
            result = environment.wait() => Ok(result),
            reason = stop.requested() => Err(reason),
        };
        let result = match early {
            Ok(result) => result,
            Err(reason) => {
                environment.stop(reason).await;
                environment.wait().await
            }
        };
        if let Err(error) = self.remove(job.id).await {
            eprintln!("job {}: removing its environment failed: {error}", job.id);
        }
        result
    }
}

/// An environment that is a task of the runner's own process.
pub(crate) struct Task {
    signal: StopSignal,
    handle: JoinHandle<Result<Execution, ExecutorError>>,
}

impl Task {
    /// Spawns the task `run` makes, handing it the stop requests [`Environment::stop`] sends.
    pub(crate) fn spawn<F>(run: impl FnOnce(Stop) -> F) -> Box<dyn Environment>
    where
        F: Future<Output = Result<Execution, ExecutorError>> + Send + 'static,
    {
        let (signal, stop) = Stop::channel();
        Box::new(Self {
            signal,
            handle: tokio::spawn(run(stop)),
        })
    }
}

#[async_trait]
impl Environment for Task {
    async fn wait(&mut self) -> Result<Execution, ExecutorError> {
        match (&mut self.handle).await {
            Ok(result) => result,
            Err(error) => Err(ExecutorError::Spawn(std::io::Error::other(error))),
        }
    }

    async fn stop(&mut self, reason: StopReason) {
        self.signal.send(reason);
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        // Aborting drops the command's handle, which kills it.
        self.handle.abort();
    }
}
