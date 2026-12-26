//! A started `codehub` process.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::{BOUND, TestDatabase, env};

/// A started `codehub` process, killed when dropped.
pub struct Server {
    child: Child,
    /// The URL the server answers on.
    pub base: String,
    stderr: Receiver<String>,
    stdout: Arc<Mutex<Vec<String>>>,
}

impl Server {
    /// Starts `binary`, the built `codehub`, in its default OIDC mode on `127.0.0.1:0` against
    /// `database`, the object store and the Dex of the check environment, accepting tokens for
    /// `audience`, and waits for the line that names its address.
    ///
    /// # Panics
    ///
    /// Panics if a variable of the check environment is not set or the process does not print that
    /// line within the bound.
    #[must_use]
    pub fn start(binary: &Path, database: &TestDatabase, audience: &str) -> Self {
        Self::start_with(binary, database, &[("CODEHUB_OIDC_AUDIENCE", audience)])
    }

    /// Starts `binary` as [`Server::start`] does, with `variables` set after the check
    /// environment's: one of them replaces the variable of the same name (`CODEHUB_OIDC_ISSUER`
    /// is Dex's until one does), the others add to it. No audience is set.
    ///
    /// # Panics
    ///
    /// Panics where [`Server::start`] does, and where the first line is not the one that names
    /// the address.
    #[must_use]
    pub fn start_with(binary: &Path, database: &TestDatabase, variables: &[(&str, &str)]) -> Self {
        Self::try_start_with(binary, database, variables)
            .unwrap_or_else(|line| panic!("codehub did not start: {line}"))
    }

    /// Starts `binary` as [`Server::start_with`] does.
    ///
    /// # Errors
    ///
    /// The first line of stderr, where it is not the line that names the address.
    ///
    /// # Panics
    ///
    /// Panics where [`Server::start`] does.
    pub fn try_start_with(
        binary: &Path,
        database: &TestDatabase,
        variables: &[(&str, &str)],
    ) -> Result<Self, String> {
        Self::try_start_role(binary, None, database, variables)
    }

    /// Starts `binary` as [`Server::try_start_with`] does, as the role `role` (`api`, `worker`,
    /// ...), or with no subcommand where it is `None`.
    ///
    /// # Errors
    ///
    /// The first line of stderr, where it is not the line that names the address.
    ///
    /// # Panics
    ///
    /// Panics where [`Server::start`] does.
    pub fn try_start_role(
        binary: &Path,
        role: Option<&str>,
        database: &TestDatabase,
        variables: &[(&str, &str)],
    ) -> Result<Self, String> {
        let mut child = Command::new(binary)
            .args(role)
            .env("CODEHUB_LISTEN", "127.0.0.1:0")
            .env("CODEHUB_POSTGRES_URL", database.url())
            .env("CODEHUB_S3_ENDPOINT", env("CODEHUB_TEST_S3_ENDPOINT"))
            .env("CODEHUB_S3_REGION", env("CODEHUB_TEST_S3_REGION"))
            .env("CODEHUB_S3_BUCKET", env("CODEHUB_TEST_S3_BUCKET"))
            .env("CODEHUB_S3_ACCESS_KEY", env("CODEHUB_TEST_S3_ACCESS_KEY"))
            .env("CODEHUB_S3_SECRET_KEY", env("CODEHUB_TEST_S3_SECRET_KEY"))
            .env("CODEHUB_OIDC_ISSUER", env("CODEHUB_TEST_OIDC_ISSUER"))
            .envs(variables.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (sender, stderr) = channel();
        let pipe = child.stderr.take().unwrap();
        // The pipe is read to its end so the child never blocks writing to it.
        std::thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let stdout = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&stdout);
        let pipe = child.stdout.take().unwrap();
        // Read to its end too, and kept: the log is written there.
        std::thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                kept.lock().unwrap().push(line);
            }
        });
        let mut server = Self {
            child,
            base: String::new(),
            stderr,
            stdout,
        };
        let line = server
            .stderr
            .recv_timeout(BOUND)
            .expect("codehub printed a line to stderr within the bound");
        let Some(address) = line.strip_prefix("codehub listening on ") else {
            return Err(line);
        };
        server.base = format!("http://{address}");
        Ok(server)
    }

    /// The next line the process writes to standard error after the one that names its address.
    ///
    /// # Panics
    ///
    /// Panics if the process writes none within the bound.
    #[must_use]
    pub fn next_stderr_line(&self) -> String {
        self.stderr
            .recv_timeout(BOUND)
            .expect("codehub printed another line to stderr within the bound")
    }

    /// The lines the process has written to standard output so far.
    ///
    /// # Panics
    ///
    /// Panics if a reader of the output panicked.
    #[must_use]
    pub fn stdout_lines(&self) -> Vec<String> {
        self.stdout.lock().unwrap().clone()
    }

    /// Sends the signal `name` (`TERM`, `INT`) to the process and returns how it exited.
    ///
    /// # Panics
    ///
    /// Panics if the signal cannot be sent or the process is still running after the bound.
    pub fn signal(&mut self, name: &str) -> ExitStatus {
        let sent = Command::new("kill")
            .args([format!("-{name}"), self.child.id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success(), "kill -{name} failed");
        let deadline = Instant::now() + BOUND;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "codehub is still running");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// `settings` as the borrowed pairs [`Server::start_with`] takes.
#[must_use]
pub fn pairs<'a>(settings: &'a [(&'static str, String)]) -> Vec<(&'a str, &'a str)> {
    settings
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect()
}

impl Drop for Server {
    fn drop(&mut self) {
        if self.child.try_wait().unwrap().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
