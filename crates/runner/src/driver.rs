//! The executor driver port (ADR 0096): starts a disposable environment, waits for its end, stops
//! and removes it, each an operation of its own, and lists the environments it holds for the sweep
//! (ADR 0080). It speaks only of environments, and names no job, check or repository; the runner
//! turns a job into an environment.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;

/// A file the environment starts with.
#[derive(Clone, PartialEq, Eq)]
pub struct EnvironmentFile {
    /// Where the file is in the environment: an absolute path.
    pub path: PathBuf,
    /// Its bytes.
    pub bytes: Vec<u8>,
    /// Its permission bits.
    pub mode: u32,
}

impl fmt::Debug for EnvironmentFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // A file may hold a secret, such as a job token.
        f.debug_struct("EnvironmentFile")
            .field("path", &self.path)
            .field("bytes", &self.bytes.len())
            .field("mode", &format_args!("{:o}", self.mode))
            .finish()
    }
}

/// What an environment is made of.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Environment {
    /// A name for the environment, unique among those the runner starts, for its logs and its
    /// directory.
    pub name: String,
    /// The image the environment is made from, where its backend makes environments from images;
    /// a backend that runs programs of its own machine takes none.
    pub image: Option<String>,
    /// The program to run and its arguments.
    pub command: Vec<String>,
    /// The variables the program is given, and no other but those the driver states.
    pub variables: Vec<(String, String)>,
    /// The files the environment starts with.
    pub files: Vec<EnvironmentFile>,
    /// How long the environment may run before its backend ends it, where the backend can end
    /// one by itself: a bound for an environment no runner watches any more, beyond the stop the
    /// runner asks.
    pub deadline: Option<Duration>,
}

/// How an environment's program ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum End {
    /// It exited with this code.
    Exited(i32),
    /// The signal of this number ended it.
    Signalled(u8),
    /// The driver stopped it because it was asked to.
    Stopped,
    /// The backend ended the environment, as [`Ended::reason`] says, and its program gave no exit
    /// code.
    Terminated,
}

/// How an environment ended, and the end of what its program wrote.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Ended {
    /// How its program ended.
    pub end: End,
    /// Why the backend says it ended, where it says more than the end itself, such as that its
    /// memory ran out.
    pub reason: Option<String>,
    /// The end of the program's combined output, as the backend keeps it.
    pub log: String,
}

/// Why a driver could not start, wait for, stop or remove an environment.
#[derive(Debug)]
pub enum DriverError {
    /// The environment could not be made or removed.
    Environment(std::io::Error),
    /// The environment's program could not be started.
    Start(std::io::Error),
    /// The driver holds no started environment of this name.
    Unknown(String),
}

impl fmt::Display for DriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Environment(error) => {
                write!(f, "making or removing the environment failed: {error}")
            }
            Self::Start(error) => write!(f, "starting the environment's program failed: {error}"),
            Self::Unknown(name) => write!(f, "no environment {name} was started"),
        }
    }
}

impl std::error::Error for DriverError {}

/// How far a driver keeps an environment from the machine and from other environments, as a
/// pool's least isolation names it (ADR 0080).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Isolation {
    /// None: the environment's program runs as the runner's user on the runner's machine.
    None,
    /// A container of its own.
    Container,
    /// A virtual machine of its own.
    Vm,
}

/// Starts environments on one backend, each by its name, as operations of their own: the runner
/// bounds a start by its start timeout apart from the wait that follows (ADR 0080).
#[async_trait]
pub trait Driver: Send + Sync {
    /// How far the driver isolates an environment. Only a driver that isolates leaves environments
    /// a runner that ended may not have removed, so only its environments are swept.
    fn isolation(&self) -> Isolation;

    /// Makes `environment` and starts its program, and returns once the program runs. A start
    /// that is abandoned, its future dropped, leaves what it made for [`Driver::remove`].
    ///
    /// # Errors
    ///
    /// A [`DriverError`] where the environment could not be made or its program not started.
    async fn start(&self, environment: &Environment) -> Result<(), DriverError>;

    /// Waits for the program of the started environment `name` to end. Where [`Driver::stop`]
    /// was asked, it returns [`End::Stopped`] once the program has gone.
    ///
    /// # Errors
    ///
    /// A [`DriverError`] where no such environment was started or the backend could not be asked.
    async fn wait(&self, name: &str) -> Result<Ended, DriverError>;

    /// Asks the program of the started environment `name` to end, and returns without waiting for
    /// it: the termination request, then a kill after a grace period, are the backend's. Stopping
    /// an environment that is not there, or has ended, succeeds.
    ///
    /// # Errors
    ///
    /// A [`DriverError`] where the backend could not be asked.
    async fn stop(&self, name: &str) -> Result<(), DriverError>;

    /// The names of the environments the driver holds on its backend, whether or not this
    /// runner started them, for the sweep.
    ///
    /// # Errors
    ///
    /// A [`DriverError`] where the backend could not be asked.
    async fn list(&self) -> Result<Vec<String>, DriverError>;

    /// Removes the environment named `name`, with what its program left running, whether or not
    /// this runner started it. Removing one that is not there succeeds.
    ///
    /// # Errors
    ///
    /// A [`DriverError`] where the backend could not remove it.
    async fn remove(&self, name: &str) -> Result<(), DriverError>;
}
