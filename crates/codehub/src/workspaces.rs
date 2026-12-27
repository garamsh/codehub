//! The settings of workspaces: when an idle one expires (ADR 0075).

use std::time::Duration;

use clap::Args;

use crate::settings::SECONDS_PER_DAY;

/// The default of `--workspace-idle-days`.
const DEFAULT_WORKSPACE_IDLE_DAYS: u32 = 30;

/// The most `--workspace-idle-days` takes: a century, far inside what the store can date.
const MAX_WORKSPACE_IDLE_DAYS: i64 = 36_500;

/// When an idle workspace expires (ADR 0075).
#[derive(Args, Debug)]
pub struct ExpiryOptions {
    /// The days a workspace may go with nothing recorded into it before it is closed without
    /// landing; 0 never closes one. A workspace with a run that has not ended stays.
    #[arg(
        long,
        env = "CODEHUB_WORKSPACE_IDLE_DAYS",
        default_value_t = DEFAULT_WORKSPACE_IDLE_DAYS,
        value_parser = clap::value_parser!(u32).range(0..=MAX_WORKSPACE_IDLE_DAYS)
    )]
    pub workspace_idle_days: u32,
}

impl ExpiryOptions {
    /// The idle time after which a workspace expires; `None` where none does.
    pub(crate) fn idle(&self) -> Option<Duration> {
        (self.workspace_idle_days > 0)
            .then(|| Duration::from_secs(u64::from(self.workspace_idle_days) * SECONDS_PER_DAY))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{Cli, Role};
    use crate::test_settings::command_line;

    #[test]
    fn workspaces_expire_after_thirty_days_unless_set_and_never_at_zero() {
        let idle = |words: &[&str]| {
            let line = command_line(
                &[
                    &[
                        "worker",
                        "--postgres-url=postgres://db.example/codehub",
                        "--s3-endpoint=http://objects.example:9000",
                        "--s3-region=eu-test-1",
                        "--s3-bucket=bucket",
                        "--s3-access-key=access",
                        "--s3-secret-key=secret",
                    ][..],
                    words,
                ]
                .concat(),
            );
            match Cli::try_from_args(line).map(|cli| cli.role) {
                Ok(Role::Worker(options)) => Some(options.expiry.idle()),
                _ => None,
            }
        };

        assert_eq!(
            idle(&[]),
            Some(Some(Duration::from_secs(30 * 24 * 60 * 60)))
        );
        assert_eq!(idle(&["--workspace-idle-days=0"]), Some(None));
        assert_eq!(idle(&["--workspace-idle-days=36501"]), None);
    }
}
