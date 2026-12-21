//! The host driver (ADR 0096): an environment is a directory of this machine, and its program a
//! process group of the runner's user started in it. It isolates nothing: a runner on it must be
//! trusted with what its jobs run.

use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use rustix::process::{Pid, Signal};
use rustix::rand::{GetRandomFlags, getrandom};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::driver::{Driver, DriverError, End, Ended, Environment, Isolation, Stop};

/// What the name of each environment's directory under the work directory starts with.
const ENVIRONMENT_DIR_PREFIX: &str = "codehub-env-";

/// How much of the program's output the log keeps.
pub const LOG_LIMIT: usize = 64 * 1024;

/// How long a stopped program has to end after it is asked to, before it is killed. It exceeds
/// the job agent's own grace for its command.
pub const STOP_GRACE: Duration = Duration::from_secs(10);

/// How long the driver waits for the program's output to end once it has exited.
const DRAIN_WAIT: Duration = Duration::from_secs(5);

/// Starts environments as directories and processes of this machine.
pub struct HostDriver {
    work_dir: PathBuf,
    cache_dir: PathBuf,
    cache_size: Option<u64>,
    hidden: Vec<String>,
    grace: Duration,
}

impl HostDriver {
    /// A driver that makes each environment's directory under `work_dir`, and gives every
    /// environment `work_dir/objects` as its object cache in `CODEHUB_CACHE_DIR`, so that the jobs
    /// of a runner share one cache (issue #447 item 19).
    #[must_use]
    pub fn new(work_dir: PathBuf) -> Self {
        Self {
            cache_dir: work_dir.join("objects"),
            cache_size: None,
            work_dir,
            hidden: Vec::new(),
            grace: STOP_GRACE,
        }
    }

    /// The same driver, keeping the runner's variable `name` from every environment, as it keeps
    /// every `CODEHUB_*` variable of its own.
    #[must_use]
    pub fn hiding(mut self, name: String) -> Self {
        self.hidden.push(name);
        self
    }

    /// The same driver, giving every environment `size` in `CODEHUB_CACHE_MAX_BYTES` as the most
    /// bytes the shared object cache keeps between jobs.
    #[must_use]
    pub const fn with_cache_size(mut self, size: u64) -> Self {
        self.cache_size = Some(size);
        self
    }

    /// Removes the environment directories a runner that was killed left under the work
    /// directory, and returns how many. Called before the runner claims, it removes no
    /// environment of its own; runners do not share a work directory.
    ///
    /// # Errors
    ///
    /// An I/O error while listing the work directory or removing one.
    pub async fn clear(&self) -> std::io::Result<usize> {
        let mut entries = match tokio::fs::read_dir(&self.work_dir).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error),
        };
        let mut removed = 0;
        while let Some(entry) = entries.next_entry().await? {
            if !entry
                .file_name()
                .to_string_lossy()
                .starts_with(ENVIRONMENT_DIR_PREFIX)
            {
                continue;
            }
            match tokio::fs::remove_dir_all(entry.path()).await {
                Ok(()) => removed += 1,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(removed)
    }

    /// The same driver, giving a stopped program `grace` to end before it is killed.
    #[must_use]
    pub const fn with_grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    async fn run_in(
        &self,
        dir: &Path,
        environment: &Environment,
        mut stop: Stop,
    ) -> Result<Ended, DriverError> {
        // A file lands under the directory at its path, and a variable that names the file's
        // path names where it landed.
        let mut placed = Vec::new();
        for file in &environment.files {
            let at = dir.join(inside(&file.path));
            if let Some(parent) = at.parent() {
                private_dir(parent, true)
                    .await
                    .map_err(DriverError::Environment)?;
            }
            // The file has its mode from its creation, so no other user reads it meanwhile.
            let mut written = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(file.mode)
                .open(&at)
                .await
                .map_err(DriverError::Environment)?;
            written
                .write_all(&file.bytes)
                .await
                .map_err(DriverError::Environment)?;
            written.flush().await.map_err(DriverError::Environment)?;
            placed.push((file.path.display().to_string(), at.display().to_string()));
        }
        let Some((program, arguments)) = environment.command.split_first() else {
            return Err(DriverError::Start(std::io::Error::other(
                "the environment names no program",
            )));
        };
        let mut command = Command::new(program);
        command
            .args(arguments)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("CODEHUB_") {
                command.env_remove(&name);
            }
        }
        for name in &self.hidden {
            command.env_remove(name);
        }
        // The headers of the runner's trace export may hold the collector's credential.
        for name in [
            "OTEL_EXPORTER_OTLP_HEADERS",
            "OTEL_EXPORTER_OTLP_TRACES_HEADERS",
        ] {
            command.env_remove(name);
        }
        for (name, value) in &environment.variables {
            let value = placed
                .iter()
                .find(|(path, _)| path == value)
                .map_or(value, |(_, at)| at);
            command.env(name, value);
        }
        command.env("CODEHUB_CACHE_DIR", &self.cache_dir);
        if let Some(size) = self.cache_size {
            command.env("CODEHUB_CACHE_MAX_BYTES", size.to_string());
        }
        let mut child = command.spawn().map_err(DriverError::Start)?;
        let group = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw);
        let log = Arc::new(Mutex::new(Tail::default()));
        let mut drains = Vec::new();
        if let Some(out) = child.stdout.take() {
            drains.push(tokio::spawn(read_into(out, Arc::clone(&log))));
        }
        if let Some(err) = child.stderr.take() {
            drains.push(tokio::spawn(read_into(err, Arc::clone(&log))));
        }
        let end = tokio::select! {
            status = child.wait() => {
                let status = status.map_err(DriverError::Start)?;
                match (status.code(), status.signal()) {
                    (Some(code), _) => End::Exited(code),
                    (None, Some(signal)) => End::Signalled(u8::try_from(signal).unwrap_or(u8::MAX)),
                    (None, None) => End::Exited(-1),
                }
            }
            () = stop.requested() => {
                signal(group, Signal::TERM);
                if tokio::time::timeout(self.grace, child.wait()).await.is_err() {
                    signal(group, Signal::KILL);
                    let _ = child.wait().await;
                }
                End::Stopped
            }
        };
        // Whatever the program left running in its group goes with it.
        signal(group, Signal::KILL);
        let aborts: Vec<_> = drains
            .iter()
            .map(tokio::task::JoinHandle::abort_handle)
            .collect();
        let drained = async {
            for drain in drains {
                let _ = drain.await;
            }
        };
        if tokio::time::timeout(DRAIN_WAIT, drained).await.is_err() {
            for abort in aborts {
                abort.abort();
            }
        }
        let log = log.lock().unwrap_or_else(PoisonError::into_inner).text();
        Ok(Ended { end, log })
    }
}

#[async_trait]
impl Driver for HostDriver {
    fn isolation(&self) -> Isolation {
        Isolation::None
    }

    async fn run(&self, environment: &Environment, stop: Stop) -> Result<Ended, DriverError> {
        let dir = self.work_dir.join(format!(
            "{ENVIRONMENT_DIR_PREFIX}{}-{:016x}",
            environment.name,
            random().map_err(DriverError::Environment)?
        ));
        tokio::fs::create_dir_all(&self.work_dir)
            .await
            .map_err(DriverError::Environment)?;
        private_dir(&dir, false)
            .await
            .map_err(DriverError::Environment)?;
        let result = self.run_in(&dir, environment, stop).await;
        if let Err(error) = tokio::fs::remove_dir_all(&dir).await {
            eprintln!(
                "environment {}: removing {} failed: {error}",
                environment.name,
                dir.display()
            );
        }
        result
    }

    /// An environment of this driver is removed by the run that made it, and a program it left
    /// is not one the driver could tell from the runner's own: there is nothing to sweep.
    async fn list(&self) -> Result<Vec<String>, DriverError> {
        Ok(Vec::new())
    }

    async fn remove(&self, _: &str) -> Result<(), DriverError> {
        Ok(())
    }
}

/// `path` as a path under a directory: its normal components only.
fn inside(path: &Path) -> PathBuf {
    path.components()
        .filter(|component| matches!(component, Component::Normal(_)))
        .collect()
}

fn random() -> std::io::Result<u64> {
    let mut bytes = [0_u8; 8];
    let mut filled = 0;
    while filled < bytes.len() {
        let rest = bytes.get_mut(filled..).unwrap_or_default();
        filled += getrandom(rest, GetRandomFlags::empty()).map_err(std::io::Error::from)?;
    }
    Ok(u64::from_le_bytes(bytes))
}

/// Sends `signal` to every process of `group`, ignoring that none is left.
fn signal(group: Option<Pid>, signal: Signal) {
    if let Some(group) = group {
        let _ = rustix::process::kill_process_group(group, signal);
    }
}

async fn read_into(mut reader: impl AsyncRead + Unpin, tail: Arc<Mutex<Tail>>) {
    let mut buffer = [0_u8; 8192];
    while let Ok(read) = reader.read(&mut buffer).await {
        if read == 0 {
            break;
        }
        tail.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(buffer.get(..read).unwrap_or_default());
    }
}

/// The end of a byte stream, at most [`LOG_LIMIT`] bytes of it kept.
#[derive(Default)]
struct Tail {
    bytes: Vec<u8>,
}

impl Tail {
    fn push(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
        if self.bytes.len() > 2 * LOG_LIMIT {
            self.bytes.drain(..self.bytes.len() - LOG_LIMIT);
        }
    }

    /// The kept bytes as text, cut so that it starts on a character boundary.
    fn text(&self) -> String {
        let start = self.bytes.len().saturating_sub(LOG_LIMIT);
        let kept = self.bytes.get(start..).unwrap_or_default();
        let skip = kept
            .iter()
            .take(3)
            .take_while(|byte| (**byte & 0xC0) == 0x80)
            .count();
        String::from_utf8_lossy(kept.get(skip..).unwrap_or_default()).into_owned()
    }
}

#[cfg(test)]
mod tests;

/// Makes `dir` readable by the runner's user only, with its missing parents where `parents`.
async fn private_dir(dir: &Path, parents: bool) -> std::io::Result<()> {
    let dir = dir.to_owned();
    tokio::task::spawn_blocking(move || {
        std::fs::DirBuilder::new()
            .recursive(parents)
            .mode(0o700)
            .create(&dir)
    })
    .await
    .map_err(std::io::Error::other)?
}
