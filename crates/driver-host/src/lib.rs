//! The host driver (ADR 0096): an environment is a directory of this machine, and its program a
//! process group of the runner's user started in it. It isolates nothing: a runner on it must be
//! trusted with what its jobs run. It implements the driver port of the crate `runner`.

use std::collections::HashMap;
use std::fs::{File, TryLockError};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use runner::driver::{Driver, DriverError, End, Ended, Environment, Isolation};
use rustix::process::{Pid, Signal, geteuid};
use rustix::rand::{GetRandomFlags, getrandom};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tokio::task::JoinHandle;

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
    /// The environments whose start was asked and that are not yet removed, by name.
    started: Mutex<HashMap<String, Arc<Held>>>,
}

/// An environment whose start was asked, recorded before anything of it is made, so that a start
/// that is abandoned leaves [`Driver::remove`] what it made.
#[derive(Default)]
struct Held {
    /// The environment's directory, recorded before it is made.
    dir: Mutex<Option<PathBuf>>,
    /// The lock on the directory, once it is made (see [`make_locked`]).
    lock: Mutex<Option<File>>,
    /// The program, once started.
    program: OnceLock<Started>,
}

/// A started program: its process and the reading of its output, until it is removed.
struct Started {
    /// The program, until a wait or the removal takes it.
    child: Mutex<Option<Child>>,
    /// The program's process group.
    group: Option<Pid>,
    log: Arc<Mutex<Tail>>,
    /// The tasks reading the program's output into the log, until a wait takes them.
    drains: Mutex<Vec<JoinHandle<()>>>,
    /// Set once a stop is asked.
    stop: watch::Sender<bool>,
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
            started: Mutex::new(HashMap::new()),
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

    /// Removes the environment directories that runners now dead left under the work directory,
    /// and returns how many. One whose runner lives is locked by it (see [`make_locked`]) and is left,
    /// so runners may share a work directory; so is one of another user.
    ///
    /// # Errors
    ///
    /// An I/O error while listing the work directory, or locking or removing a directory there.
    pub async fn clear(&self) -> std::io::Result<usize> {
        let work_dir = self.work_dir.clone();
        blocking(move || {
            let entries = match std::fs::read_dir(&work_dir) {
                Ok(entries) => entries,
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(0),
                Err(error) => return Err(error),
            };
            let mut removed = 0;
            for entry in entries {
                let entry = entry?;
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(ENVIRONMENT_DIR_PREFIX)
                    && remove_abandoned(&entry.path())?
                {
                    removed += 1;
                }
            }
            Ok(removed)
        })
        .await
    }

    /// The same driver, giving a stopped program `grace` to end before it is killed.
    #[must_use]
    pub const fn with_grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    /// Places the environment's files under `dir` and starts its program there.
    async fn spawn_in(
        &self,
        dir: &Path,
        environment: &Environment,
    ) -> Result<Spawned, DriverError> {
        // A file lands under the directory at its path, and a variable that names the file's
        // path names where it landed.
        let mut placed = Vec::new();
        for file in &environment.files {
            let at = dir.join(inside(&file.path));
            if let Some(parent) = at.parent() {
                let parent = parent.to_owned();
                blocking(move || private_dir(&parent, true))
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
        Ok(Spawned {
            child,
            group,
            log,
            drains,
        })
    }

    /// The environment `name` whose start was asked.
    fn get(&self, name: &str) -> Option<Arc<Held>> {
        self.started
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .cloned()
    }

    /// Makes and locks the environment's directory under the work directory, recording each
    /// directory in `held` before it is made.
    async fn claim(&self, held: &Held, name: &str) -> std::io::Result<PathBuf> {
        let work_dir = self.work_dir.clone();
        blocking(move || std::fs::create_dir_all(&work_dir)).await?;
        loop {
            let dir = self
                .work_dir
                .join(format!("{ENVIRONMENT_DIR_PREFIX}{name}-{:016x}", random()?));
            *held.dir.lock().unwrap_or_else(PoisonError::into_inner) = Some(dir.clone());
            let made = dir.clone();
            // A runner that starts between the making and the lock takes the lock first and
            // removes the directory; another is made then.
            if let Some(lock) = blocking(move || make_locked(&made)).await? {
                *held.lock.lock().unwrap_or_else(PoisonError::into_inner) = Some(lock);
                return Ok(dir);
            }
        }
    }
}

/// A program just started, with the tasks reading its output.
struct Spawned {
    child: Child,
    group: Option<Pid>,
    log: Arc<Mutex<Tail>>,
    drains: Vec<JoinHandle<()>>,
}

#[async_trait]
impl Driver for HostDriver {
    fn isolation(&self) -> Isolation {
        Isolation::None
    }

    /// Makes the environment's directory, places its files and starts its program, which is
    /// running when this returns: the host driver starts at once.
    async fn start(&self, environment: &Environment) -> Result<(), DriverError> {
        let held = {
            let mut started = self.started.lock().unwrap_or_else(PoisonError::into_inner);
            if started.contains_key(&environment.name) {
                return Err(DriverError::Environment(std::io::Error::new(
                    ErrorKind::AlreadyExists,
                    format!("environment {} is already started", environment.name),
                )));
            }
            let held = Arc::new(Held::default());
            started.insert(environment.name.clone(), Arc::clone(&held));
            held
        };
        let made = match self.claim(&held, &environment.name).await {
            Ok(dir) => self.spawn_in(&dir, environment).await,
            Err(error) => Err(DriverError::Environment(error)),
        };
        match made {
            Ok(spawned) => {
                let (stop, _) = watch::channel(false);
                // The program is set once, by the one start its name allows.
                let _ = held.program.set(Started {
                    child: Mutex::new(Some(spawned.child)),
                    group: spawned.group,
                    log: spawned.log,
                    drains: Mutex::new(spawned.drains),
                    stop,
                });
                Ok(())
            }
            Err(error) => {
                if let Err(removing) = self.remove(&environment.name).await {
                    eprintln!("environment {}: {removing}", environment.name);
                }
                Err(error)
            }
        }
    }

    /// Waits for the program to exit, or, once a stop is asked, sends its process group `SIGTERM`
    /// and `SIGKILL` after the grace; then kills what it left running in its group and returns the
    /// end of its output.
    async fn wait(&self, name: &str) -> Result<Ended, DriverError> {
        let held = self
            .get(name)
            .ok_or_else(|| DriverError::Unknown(name.to_owned()))?;
        let Some(started) = held.program.get() else {
            return Err(DriverError::Unknown(name.to_owned()));
        };
        let taken = started
            .child
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(mut child) = taken else {
            return Err(DriverError::Unknown(name.to_owned()));
        };
        let mut stop = started.stop.subscribe();
        let end = tokio::select! {
            status = child.wait() => {
                let status = status.map_err(DriverError::Start)?;
                match (status.code(), status.signal()) {
                    (Some(code), _) => End::Exited(code),
                    (None, Some(signal)) => End::Signalled(u8::try_from(signal).unwrap_or(u8::MAX)),
                    (None, None) => End::Exited(-1),
                }
            }
            () = stopped(&mut stop) => {
                signal(started.group, Signal::TERM);
                if tokio::time::timeout(self.grace, child.wait()).await.is_err() {
                    signal(started.group, Signal::KILL);
                    let _ = child.wait().await;
                }
                End::Stopped
            }
        };
        // Whatever the program left running in its group goes with it.
        signal(started.group, Signal::KILL);
        let drains = std::mem::take(
            &mut *started
                .drains
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        let aborts: Vec<_> = drains.iter().map(JoinHandle::abort_handle).collect();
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
        let log = started
            .log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .text();
        Ok(Ended {
            end,
            reason: None,
            log,
        })
    }

    async fn stop(&self, name: &str) -> Result<(), DriverError> {
        if let Some(started) = self
            .get(name)
            .as_deref()
            .and_then(|held| held.program.get())
        {
            started.stop.send_replace(true);
        }
        Ok(())
    }

    /// An environment of this driver is removed by the runner that started it, and a program it
    /// left is not one the driver could tell from the runner's own: there is nothing to sweep.
    async fn list(&self) -> Result<Vec<String>, DriverError> {
        Ok(Vec::new())
    }

    /// Kills the program where no wait took it, with its group, and removes the directory, also
    /// of a start that was abandoned or failed. An environment this runner did not start is not
    /// one it can find: removing it succeeds.
    ///
    /// # Errors
    ///
    /// [`DriverError::Environment`] where the directory could not be removed; the environment is
    /// kept, and removing it again tries again.
    async fn remove(&self, name: &str) -> Result<(), DriverError> {
        let Some(held) = self.get(name) else {
            return Ok(());
        };
        if let Some(started) = held.program.get() {
            let taken = started
                .child
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(mut child) = taken {
                signal(started.group, Signal::KILL);
                let _ = child.wait().await;
            }
            let drains = std::mem::take(
                &mut *started
                    .drains
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner),
            );
            for drain in drains {
                drain.abort();
            }
        }
        let dir = held
            .dir
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(dir) = dir {
            match tokio::fs::remove_dir_all(&dir).await {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(DriverError::Environment(error)),
            }
        }
        // The directory's lock goes with the environment.
        self.started
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(name);
        Ok(())
    }
}

/// Waits until `stop` holds a stop request, or forever where its sender is gone without one.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    if stop.wait_for(|stop| *stop).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Makes the environment directory `dir`, empty and readable by the runner's user only, and locks
/// it, so that nothing secret is in a directory another runner may remove; answers none where
/// another runner removed it first. The lock is an exclusive `flock` on the directory itself,
/// which the kernel frees when the runner dies however it dies, so a directory whose lock can be
/// taken has no living runner.
fn make_locked(dir: &Path) -> std::io::Result<Option<File>> {
    private_dir(dir, false)?;
    lock(dir)
}

/// Locks the directory `dir`, or answers none where another holds its lock or it is gone.
fn lock(dir: &Path) -> std::io::Result<Option<File>> {
    let file = match File::open(dir) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    lock_opened(file, dir)
}

/// Locks `file`, the directory `dir` opened, as [`lock`] does.
fn lock_opened(file: File, dir: &Path) -> std::io::Result<Option<File>> {
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(None),
        Err(TryLockError::Error(error)) => return Err(error),
    }
    // The directory may have been removed after it was opened, by the lock's previous holder.
    Ok(dir.try_exists()?.then_some(file))
}

/// Removes the environment directory `dir` unless a living runner holds its lock or it is not a
/// directory of the runner's user, and returns whether it did.
fn remove_abandoned(dir: &Path) -> std::io::Result<bool> {
    let metadata = match std::fs::symlink_metadata(dir) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if !metadata.is_dir() || metadata.uid() != geteuid().as_raw() {
        return Ok(false);
    }
    let Some(_lock) = lock(dir)? else {
        return Ok(false);
    };
    std::fs::remove_dir_all(dir)?;
    Ok(true)
}

/// Makes `dir` readable by the runner's user only, with its missing parents where `parents`.
fn private_dir(dir: &Path, parents: bool) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(parents)
        .mode(0o700)
        .create(dir)
}

/// Runs `work`, which blocks on the file system, off the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> std::io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(std::io::Error::other)?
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
