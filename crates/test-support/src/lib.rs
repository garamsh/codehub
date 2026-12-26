//! Helpers that the tests of more than one package share: the check environment, a fresh
//! PostgreSQL database, the in-memory deployment, a started `codehub`, a user's `ch`, a
//! token from Keycloak, a token endpoint that takes `private_key_jwt` and the contract scenarios
//! of the driven ports.
//!
//! Every helper panics when something is not as expected, as a failed assertion does, so a test
//! calls it without handling a `Result`. Every wait is bounded.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "the helpers panic as a failed assertion does, and the test exemptions in clippy.toml do not reach a library"
)]

mod ch;
pub mod contract;
mod database;
mod deployment;
mod keycloak;
mod memory_deployment;
mod server;
pub mod tls;
mod token_endpoint;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub use ch::{ChUser, Run};
pub use database::TestDatabase;
pub use deployment::assert_contract;
pub use keycloak::{
    introspection_settings, keycloak_token, token_endpoint, wait_for_token_endpoint,
};
pub use memory_deployment::{Definitions, MemoryDeployment, Taught};
pub use server::{Server, pairs};
pub use token_endpoint::{TokenEndpoint, signer, signing_key};

/// How long a start, a shutdown or one run of `ch` may take.
const BOUND: Duration = Duration::from_secs(60);

/// The value of the environment variable `name`, which `make test` and `make e2e` set.
///
/// # Panics
///
/// Panics if it is not set.
#[must_use]
pub fn env(name: &str) -> String {
    std::env::var(name)
        .unwrap_or_else(|_| panic!("{name} is not set; run through `make test` or `make e2e`"))
}

/// A name no other test of any run uses: `prefix`, the process and a counter.
#[must_use]
pub fn unique(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!(
        "{prefix}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// The `job-agent` binary the workspace built beside the running test, which a runner's host
/// driver starts in each job's directory (ADR 0096).
///
/// # Panics
///
/// Panics if it was not built; `make test` builds every binary of the workspace before any test
/// runs.
#[must_use]
pub fn job_agent() -> std::path::PathBuf {
    let test = std::env::current_exe().unwrap_or_default();
    test.ancestors()
        .map(|dir| dir.join("job-agent"))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| {
            panic!(
                "no job-agent beside {}; build the workspace first, as `make test` does",
                test.display()
            )
        })
}
