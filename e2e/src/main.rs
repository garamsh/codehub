//! `e2e-stack`, the harness the e2e targets of the Makefile run their tests under. It writes the
//! throwaway keys a stack reads, brings the stack up with `docker compose up --wait`, runs the
//! command given after `--`, and takes the stack and its keys down whatever the command's outcome,
//! an interrupt or a termination included. It exits with the command's code.
//!
//! - `e2e-stack <stack> -- <command>...` runs `command` around one of the stacks below.
//! - `e2e-stack keys <dir>` writes the keys alone into `dir`, a directory that exists.
//! - `e2e-stack secret <file>` writes a throwaway password into `file`, which does not exist yet.
//!
//! The stacks, named by the variables of `dev/test.env` and the Makefile:
//! - `registry`: zot, and the zot that serves SPIFFE mTLS, the `registry` profile of
//!   `CODEHUB_E2E_COMPOSE`, added to the running check services, with their keys in
//!   `CODEHUB_REGISTRY_E2E_DIR`;
//! - `garam`: `CODEHUB_GARAM_E2E_COMPOSE` as the project `CODEHUB_GARAM_E2E_PROJECT`, with its keys
//!   in `CODEHUB_GARAM_E2E_DIR`;
//! - `pg-modes`: the `pg-modes` profile of `CODEHUB_E2E_COMPOSE` as the project
//!   `CODEHUB_PG_MODES_PROJECT`.
//!
//! Every one reads the environment file `CODEHUB_E2E_COMPOSE_ENV`.

mod keys;

use std::error::Error;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, ExitStatus};

use tokio::process::Command;
use tokio::signal::unix::{Signal, SignalKind, signal};

/// How the harness is called.
const USAGE: &str = "usage: e2e-stack <registry|garam|pg-modes> -- <command>..., e2e-stack keys <dir>, \
     or e2e-stack secret <file>";

/// The exit code after an interrupt, as a shell reports one.
const INTERRUPTED: u8 = 130;

/// The exit code after a termination, as a shell reports one.
const TERMINATED: u8 = 143;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match harness().await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("e2e-stack: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Reads the arguments and does what they ask.
async fn harness() -> Result<ExitCode, Box<dyn Error>> {
    // Taken over before anything starts, so neither signal ends the harness before the stack is
    // down: an interrupt reaches the command from the terminal as well, and a termination is passed
    // on to it.
    let mut signals = Signals {
        interrupt: signal(SignalKind::interrupt())?,
        terminate: signal(SignalKind::terminate())?,
    };
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    let (name, rest) = arguments.split_first().ok_or(USAGE)?;
    let name = name.to_str().ok_or(USAGE)?;
    if name == "keys" {
        let dir = rest.first().ok_or(USAGE)?;
        keys::write_keys(Path::new(dir))?;
        return Ok(ExitCode::SUCCESS);
    }
    if name == "secret" {
        let file = rest.first().ok_or(USAGE)?;
        keys::write_secret(Path::new(file))?;
        return Ok(ExitCode::SUCCESS);
    }
    let command = match rest.split_first() {
        Some((separator, command)) if separator == "--" => command,
        Some(_) | None => return Err(USAGE.into()),
    };
    let stack = Stack::named(name)?;
    let outcome = stack.start_and_run(command, &mut signals).await;
    let down = stack.down().await;
    let code = outcome?;
    down?;
    Ok(code)
}

/// The two signals the harness waits on while the command runs.
struct Signals {
    /// `SIGINT`.
    interrupt: Signal,
    /// `SIGTERM`.
    terminate: Signal,
}

/// A stack the harness brings up around a command.
struct Stack {
    /// The arguments of `docker compose` before its subcommand: the environment file, the compose
    /// file, the project and the profile.
    compose: Vec<OsString>,
    /// The arguments after `up --detach --wait`: the wait's bound and the services to start.
    up: Vec<OsString>,
    /// The subcommand, with its arguments, that takes the stack down.
    down: Vec<OsString>,
    /// The directory of throwaway keys the stack reads, written before it starts and removed after.
    keys: Option<PathBuf>,
}

impl Stack {
    /// The stack `name`, from the variables that name its files, project and keys.
    fn named(name: &str) -> Result<Self, Box<dyn Error>> {
        let env_file = var("CODEHUB_E2E_COMPOSE_ENV")?;
        match name {
            "registry" => Ok(Self {
                compose: vec![
                    OsString::from("--env-file"),
                    env_file,
                    OsString::from("-f"),
                    var("CODEHUB_E2E_COMPOSE")?,
                    OsString::from("--profile"),
                    OsString::from("registry"),
                ],
                up: words(&[
                    "--wait-timeout",
                    "90",
                    "--no-recreate",
                    "registry",
                    "registry-ready",
                    "registry-mtls",
                    "registry-mtls-ready",
                ]),
                down: words(&[
                    "rm",
                    "--stop",
                    "--force",
                    "--volumes",
                    "registry",
                    "registry-ready",
                    "registry-mtls",
                    "registry-mtls-ready",
                ]),
                keys: Some(PathBuf::from(var("CODEHUB_REGISTRY_E2E_DIR")?)),
            }),
            "garam" => Ok(Self {
                compose: vec![
                    OsString::from("--env-file"),
                    env_file,
                    OsString::from("-f"),
                    var("CODEHUB_GARAM_E2E_COMPOSE")?,
                    OsString::from("-p"),
                    var("CODEHUB_GARAM_E2E_PROJECT")?,
                ],
                up: words(&["--wait-timeout", "180", "gateway"]),
                down: words(&["down", "--volumes", "--remove-orphans"]),
                keys: Some(PathBuf::from(var("CODEHUB_GARAM_E2E_DIR")?)),
            }),
            "pg-modes" => Ok(Self {
                compose: vec![
                    OsString::from("--env-file"),
                    env_file,
                    OsString::from("-f"),
                    var("CODEHUB_E2E_COMPOSE")?,
                    OsString::from("-p"),
                    var("CODEHUB_PG_MODES_PROJECT")?,
                    OsString::from("--profile"),
                    OsString::from("pg-modes"),
                ],
                up: words(&["--wait-timeout", "180", "pg-standby", "pgbouncer"]),
                down: words(&["down", "--volumes", "--remove-orphans"]),
                keys: None,
            }),
            other => Err(format!("no stack named {other}; {USAGE}").into()),
        }
    }

    /// Writes the keys, starts the stack and runs `command`, returning the code to exit with.
    async fn start_and_run(
        &self,
        command: &[OsString],
        signals: &mut Signals,
    ) -> Result<ExitCode, Box<dyn Error>> {
        if let Some(dir) = &self.keys {
            remove(dir)?;
            std::fs::create_dir_all(dir)?;
            keys::write_keys(dir)?;
        }
        let mut up = words(&["up", "--detach", "--wait"]);
        up.extend(self.up.iter().cloned());
        if let Err(error) = self.compose(&up).await {
            // A service that never became healthy is removed with the stack, so its log is printed
            // first: it is the only account of why it failed.
            let _ = self
                .compose(&words(&["logs", "--no-color", "--tail", "200"]))
                .await;
            self.print_health().await;
            return Err(error);
        }
        run(command, signals).await
    }

    /// Prints each container's last health probes, whose output its log does not hold. Best effort:
    /// it only adds to an error already on its way.
    async fn print_health(&self) {
        let Ok(listed) = Command::new("docker")
            .arg("compose")
            .args(&self.compose)
            .args(["ps", "--all", "--quiet"])
            .output()
            .await
        else {
            return;
        };
        let listed = String::from_utf8_lossy(&listed.stdout);
        let containers: Vec<&str> = listed.split_whitespace().collect();
        if containers.is_empty() {
            return;
        }
        let _ = Command::new("docker")
            .args(["inspect", "--format", "{{.Name}} {{json .State.Health}}"])
            .args(containers)
            .status()
            .await;
    }

    /// Takes the stack down and removes its keys.
    async fn down(&self) -> Result<(), Box<dyn Error>> {
        let down = self.compose(&self.down).await;
        if let Some(dir) = &self.keys {
            remove(dir)?;
        }
        down
    }

    /// Runs `docker compose` with the stack's arguments and then `arguments`.
    async fn compose(&self, arguments: &[OsString]) -> Result<(), Box<dyn Error>> {
        let status = Command::new("docker")
            .arg("compose")
            .args(&self.compose)
            .args(arguments)
            .status()
            .await?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("docker compose {arguments:?} exited with {status}").into())
        }
    }
}

/// Runs `command` to its end and returns the code to exit with: the command's own, or the shell's
/// code for the signal that stopped the harness.
async fn run(command: &[OsString], signals: &mut Signals) -> Result<ExitCode, Box<dyn Error>> {
    let (program, arguments) = command.split_first().ok_or(USAGE)?;
    let mut child = Command::new(program).args(arguments).spawn()?;
    let stopped = tokio::select! {
        status = child.wait() => return Ok(code(status?)),
        _ = signals.interrupt.recv() => INTERRUPTED,
        _ = signals.terminate.recv() => TERMINATED,
    };
    // An interrupt from the terminal reached the command too, so it is left to finish; a
    // termination was sent to the harness alone, so the command is killed.
    if stopped == TERMINATED {
        child.start_kill()?;
    }
    child.wait().await?;
    Ok(ExitCode::from(stopped))
}

/// The code to exit with after `status`: the command's own code, or a failure where a signal
/// ended it or the code does not fit.
fn code(status: ExitStatus) -> ExitCode {
    match status.code() {
        Some(0) => ExitCode::SUCCESS,
        Some(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        None => ExitCode::FAILURE,
    }
}

/// The value of the variable `name`, which the Makefile or `dev/test.env` sets.
fn var(name: &str) -> Result<OsString, String> {
    std::env::var_os(name).ok_or_else(|| format!("{name} is not set; run this through make"))
}

/// `list` as arguments.
fn words(list: &[&str]) -> Vec<OsString> {
    list.iter().map(|word| OsString::from(*word)).collect()
}

/// Removes `dir` and what it holds, where it exists.
fn remove(dir: &Path) -> Result<(), Box<dyn Error>> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;

    use super::*;

    fn signals() -> Signals {
        Signals {
            interrupt: signal(SignalKind::interrupt()).unwrap(),
            terminate: signal(SignalKind::terminate()).unwrap(),
        }
    }

    #[test]
    fn exits_with_the_code_the_command_exited_with() {
        assert_eq!(code(ExitStatus::from_raw(3 << 8)), ExitCode::from(3));
        assert_eq!(code(ExitStatus::from_raw(0)), ExitCode::SUCCESS);
    }

    #[test]
    fn fails_where_a_signal_ended_the_command() {
        assert_eq!(code(ExitStatus::from_raw(9)), ExitCode::FAILURE);
    }

    #[tokio::test]
    async fn runs_the_command_to_its_end_and_returns_its_code() {
        let mut signals = signals();
        let failing = run(&words(&["sh", "-c", "exit 4"]), &mut signals).await;
        assert_eq!(failing.unwrap(), ExitCode::from(4));
        let passing = run(&words(&["true"]), &mut signals).await;
        assert_eq!(passing.unwrap(), ExitCode::SUCCESS);
    }

    #[test]
    fn removes_a_directory_of_keys_and_accepts_one_already_gone() {
        let dir = std::env::temp_dir().join(format!("e2e-stack-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("inner")).unwrap();
        assert!(dir.is_dir());
        remove(&dir).unwrap();
        assert!(!dir.exists());
        remove(&dir).unwrap();
    }
}
