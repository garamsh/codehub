//! The executor check (ADR 0047): runs one job with no files and a given command through a
//! driver, with no server. The runner places the job's description in the environment and starts
//! the job agent on it, as it would for a claimed job (ADR 0096).

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use api_spec::job::JobDescription;

use crate::driver::{Driver, DriverError, End, Ended, Environment, EnvironmentFile};

/// How long the job runs before it is stopped as timed out, in seconds, where none is given.
pub const DEFAULT_TIMEOUT_SECONDS: u64 = 600;

/// Where the environment holds the job's description, which `CODEHUB_JOB` names.
pub const DESCRIPTION: &str = "/run/codehub/job.json";

/// How long past its timeout the check's environment may run before its backend ends it.
const DEADLINE_GRACE: Duration = Duration::from_secs(60);

/// What the name of the check's environment starts with. The rest is the second, counted from the
/// Unix epoch, after which an environment of that name still there is one a check that ended
/// without removing it left, and is the sweep's (ADR 0080).
pub const ENVIRONMENT_PREFIX: &str = "check-executor-";

/// How long after its timeout a check's environment is left to the check: the check stops and
/// removes it at its timeout, and this covers the stop's grace and the clocks of two machines.
pub const LEFT_AFTER: Duration = Duration::from_secs(600);

/// The exit code of a driver error, which no end of the command gives.
const DRIVER_ERROR_CODE: u8 = 125;

/// What the check prints and exits with.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Outcome {
    /// What goes to standard output: the line naming the end, then the agent's log.
    pub stdout: String,
    /// What goes to standard error.
    pub stderr: String,
    /// The process's exit code.
    pub code: u8,
}

impl Outcome {
    /// The outcome of `result`: the agent's code, which is the command's, where it exited with one
    /// from 0 to 255, 1 for any other end, and 125 for a driver error.
    #[must_use]
    pub fn of(result: Result<Ended, DriverError>) -> Self {
        match result {
            Ok(Ended { end, reason, log }) => {
                let (line, code) = match end {
                    End::Exited(code) => (
                        format!("exited with code {code}"),
                        u8::try_from(code).unwrap_or(1),
                    ),
                    End::Signalled(_) => ("ended by a signal".to_owned(), 1),
                    End::Stopped => ("stopped: timed out".to_owned(), 1),
                    End::Terminated => ("ended by the executor".to_owned(), 1),
                };
                let line = match reason {
                    Some(reason) => format!("{line} ({reason})"),
                    None => line,
                };
                Self {
                    stdout: format!("{line}\n{log}"),
                    stderr: String::new(),
                    code,
                }
            }
            Err(error) => Self {
                stdout: String::new(),
                stderr: format!("check-executor: {error}\n"),
                code: DRIVER_ERROR_CODE,
            },
        }
    }

    /// Prints the outcome and returns the exit code.
    pub fn finish(self) -> ExitCode {
        print!("{}", self.stdout);
        eprint!("{}", self.stderr);
        ExitCode::from(self.code)
    }
}

/// The environment that runs `command` through the agent `agent`, made from `image` where the
/// driver takes one, with no server, named for the sweep to take once `timeout` and
/// [`LEFT_AFTER`] have passed.
#[must_use]
pub fn environment(
    agent: &str,
    image: Option<&str>,
    command: &str,
    timeout: Duration,
) -> Environment {
    let description = JobDescription::Check {
        id: 0,
        command: command.to_owned(),
        timeout: timeout.as_secs(),
        env: [("CODEHUB_CHECK".to_owned(), "check-executor".to_owned())].into(),
        outputs: Vec::new(),
        caches: Vec::new(),
        files: Vec::new(),
    };
    Environment {
        name: format!(
            "{ENVIRONMENT_PREFIX}{}",
            seconds(SystemTime::now() + timeout + LEFT_AFTER)
        ),
        image: image.map(str::to_owned),
        command: vec![agent.to_owned()],
        variables: vec![("CODEHUB_JOB".to_owned(), DESCRIPTION.to_owned())],
        files: vec![EnvironmentFile {
            path: PathBuf::from(DESCRIPTION),
            // A description of plain strings and numbers always serializes.
            bytes: serde_json::to_vec(&description).unwrap_or_default(),
            mode: 0o644,
        }],
        deadline: Some(timeout + DEADLINE_GRACE),
    }
}

/// Runs one job with no files and `command` through `driver`'s agent `agent`, made from `image`
/// where the driver takes one, stops it as timed out once `timeout` has passed since the start was
/// asked, and removes its environment.
pub async fn run(
    driver: &dyn Driver,
    agent: &str,
    image: Option<&str>,
    command: &str,
    timeout: Duration,
) -> Outcome {
    let environment = environment(agent, image, command, timeout);
    let deadline = tokio::time::Instant::now() + timeout;
    let result = match tokio::time::timeout_at(deadline, driver.start(&environment)).await {
        Err(_elapsed) => Ok(Ended {
            end: End::Stopped,
            reason: None,
            log: String::new(),
        }),
        Ok(Err(error)) => Err(error),
        Ok(Ok(())) => {
            let waiting = driver.wait(&environment.name);
            tokio::pin!(waiting);
            tokio::select! {
                ended = &mut waiting => ended,
                () = tokio::time::sleep_until(deadline) => match driver.stop(&environment.name).await {
                    Ok(()) => waiting.await,
                    Err(error) => Err(error),
                },
            }
        }
    };
    if let Err(error) = driver.remove(&environment.name).await {
        eprintln!("check-executor: removing the environment failed: {error}");
    }
    Outcome::of(result)
}

/// `at` in seconds counted from the Unix epoch, and 0 before it.
#[must_use]
pub fn seconds(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Whether the environment `name` is a check's whose time has passed at `now`, in seconds
/// counted from the Unix epoch.
#[must_use]
pub fn left_over(name: &str, now: u64) -> bool {
    name.strip_prefix(ENVIRONMENT_PREFIX)
        .and_then(|after| after.parse::<u64>().ok())
        .is_some_and(|after| after < now)
}

#[cfg(test)]
mod tests;
