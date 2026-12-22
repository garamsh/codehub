//! The runner's core (ADR 0080, ADR 0096): the loop that claims jobs and runs each one's agent in
//! an environment of a driver, the executor check, and the two ports it is given, the job source
//! and the executor driver. It names no driver and no server: `codehub-runner` builds them.

pub mod check_executor;
pub mod core;
pub mod driver;
pub mod job_source;
