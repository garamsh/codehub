//! The executor driver port (ADR 0096): starts a disposable environment, waits for its end, and
//! stops and removes it, and lists the environments it holds for the sweep (ADR 0080). It speaks
//! only of environments, and names no job, check or repository; the runner turns a job into an
//! environment.

use std::fmt;
use std::path::PathBuf;

use async_trait::async_trait;
use tokio::sync::watch;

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
    /// The program to run and its arguments.
    pub command: Vec<String>,
    /// The variables the program is given, and no other but those the driver states.
    pub variables: Vec<(String, String)>,
    /// The files the environment starts with.
    pub files: Vec<EnvironmentFile>,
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
}

/// How an environment ended, and the end of what its program wrote.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Ended {
    /// How its program ended.
    pub end: End,
    /// The end of the program's combined output, as the backend keeps it.
    pub log: String,
}

/// Why a driver could not start an environment or wait for it.
#[derive(Debug)]
pub enum DriverError {
    /// The environment could not be made or removed.
    Environment(std::io::Error),
    /// The environment's program could not be started.
    Start(std::io::Error),
}

impl fmt::Display for DriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Environment(error) => write!(f, "making the environment failed: {error}"),
            Self::Start(error) => write!(f, "starting the job agent failed: {error}"),
        }
    }
}

impl std::error::Error for DriverError {}

/// The sending half of a stop request.
pub struct StopSignal(watch::Sender<bool>);

impl StopSignal {
    /// Asks the driver to stop the environment.
    pub fn send(&self) {
        self.0.send_replace(true);
    }
}

/// The receiving half of a stop request, which a driver watches while an environment runs.
pub struct Stop(watch::Receiver<bool>);

impl Stop {
    /// A signal and the request it sends.
    #[must_use]
    pub fn channel() -> (StopSignal, Self) {
        let (sender, receiver) = watch::channel(false);
        (StopSignal(sender), Self(receiver))
    }

    /// Waits until a stop is requested. Where the signal is dropped without one, never returns.
    pub async fn requested(&mut self) {
        loop {
            if *self.0.borrow_and_update() {
                return;
            }
            if self.0.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
}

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

/// Starts environments on one backend.
#[async_trait]
pub trait Driver: Send + Sync {
    /// How far the driver isolates an environment. Only a driver that isolates leaves environments
    /// a runner that ended may not have removed, so only its environments are swept.
    fn isolation(&self) -> Isolation;

    /// Starts `environment`, waits for its program to end, and removes it. Where `stop` requests
    /// one, stops the program and returns [`End::Stopped`].
    ///
    /// # Errors
    ///
    /// A [`DriverError`] where the environment could not be made or its program not started.
    async fn run(&self, environment: &Environment, stop: Stop) -> Result<Ended, DriverError>;

    /// The names of the environments the driver holds on its backend, whether or not this
    /// runner started them, for the sweep.
    ///
    /// # Errors
    ///
    /// A [`DriverError`] where the backend could not be asked.
    async fn list(&self) -> Result<Vec<String>, DriverError>;

    /// Removes the environment named `name`, with what its program left running. Removing one
    /// that is not there succeeds.
    ///
    /// # Errors
    ///
    /// A [`DriverError`] where the backend could not remove it.
    async fn remove(&self, name: &str) -> Result<(), DriverError>;
}
