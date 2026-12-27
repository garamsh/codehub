//! The settings of the ledger: how a landing is retried.

use std::num::NonZeroU32;

use app::use_case::ledger::landing_attempts::LandingAttempts;
use clap::Args;

/// How a landing is retried.
#[derive(Args, Debug)]
pub struct LandingOptions {
    /// The most times a landing is tried where `main` keeps moving under it, at least one; when
    /// they are spent the landing is answered as moved (ADR 0036).
    #[arg(long, env = "CODEHUB_LANDING_ATTEMPTS", default_value_t = LandingAttempts::DEFAULT)]
    pub landing_attempts: NonZeroU32,
}
