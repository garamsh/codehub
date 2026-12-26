//! `token-endpoint <key-file>`, the token endpoint the quickstart's federated mode gets
//! `codehub`'s AuthZEN tokens from by `private_key_jwt` (ADR 0124), for development only. It is
//! the tests' endpoint, `test-support`'s `TokenEndpoint`, and verifies the assertions as that one
//! does, on the loopback address alone.
//!
//! It makes its key in memory, writes it into `key-file`, a file that does not exist yet, readable
//! by the owner alone, prints the settings that have `codehub` obtain its tokens here as shell
//! `export` lines, one to a setting, and serves until an interrupt or a termination, after which
//! it removes the key file.

use std::error::Error;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use test_support::TokenEndpoint;
use tokio::signal::unix::{SignalKind, signal};

/// How the endpoint is called.
const USAGE: &str = "usage: token-endpoint <key-file>";

/// The client id template of `codehub`'s AuthZEN clients, one per organisation.
const CLIENT_ID_TEMPLATE: &str = "codehub-{organisation}";

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match serve().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("token-endpoint: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Reads the key file's path, starts the endpoint and serves until a signal.
async fn serve() -> Result<(), Box<dyn Error>> {
    // Taken over before the key file exists, so that neither signal ends the endpoint before the
    // file is removed.
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    let [path] = arguments.as_slice() else {
        return Err(USAGE.into());
    };
    let key_file = KeyFile::create(Path::new(path))?;
    let endpoint = TokenEndpoint::start(CLIENT_ID_TEMPLATE).await;
    let mut out = std::io::stdout().lock();
    for (name, value) in endpoint.authzen_settings(&key_file.0) {
        writeln!(out, "export {name}={}", quoted(&value))?;
    }
    out.flush()?;
    drop(out);
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
    drop(endpoint);
    key_file.remove()
}

/// The key file, created empty for the endpoint to write its key into, and removed when dropped.
struct KeyFile(PathBuf);

impl KeyFile {
    /// Creates `path`, which must not exist yet, readable by the owner alone, and returns it with
    /// its absolute path, which `codehub` is given whatever its working directory.
    fn create(path: &Path) -> Result<Self, Box<dyn Error>> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|error| format!("creating {}: {error}", path.display()))?;
        // Held from here, so that the file is removed where its absolute path cannot be had.
        let mut file = Self(path.to_owned());
        file.0 = file.0.canonicalize()?;
        Ok(file)
    }

    /// Removes the file, reporting a failure that dropping it would not.
    fn remove(self) -> Result<(), Box<dyn Error>> {
        std::fs::remove_file(&self.0)
            .map_err(|error| format!("removing {}: {error}", self.0.display()).into())
    }
}

impl Drop for KeyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// `value` as one shell word in single quotes.
fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}
