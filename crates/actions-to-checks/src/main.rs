//! `actions-to-checks`: prints a `.codehub/checks.toml` carried over from a folder's GitHub
//! Actions workflows (ADR 0104).

use std::process::ExitCode;

fn main() -> ExitCode {
    actions_to_checks::main(std::env::args_os())
}
