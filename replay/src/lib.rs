//! Replays the first-parent commits of a Git branch into a codehub repository, one landing per
//! commit in the branch's order, and compares what both sides did with them (issue #515).

pub mod codehub;
pub mod engine;
pub mod git;
pub mod github;
pub mod record;
pub mod report;
pub mod targets;
pub mod token;
pub mod tree;

use std::fmt;

/// Why the replay could not go on.
#[derive(Debug)]
pub enum Stop {
    /// codehub did not answer, or answered that it cannot now: the same step is tried again.
    Unavailable(String),
    /// Going on would not help.
    Failed(String),
}

impl fmt::Display for Stop {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(detail) => write!(formatter, "codehub unavailable: {detail}"),
            Self::Failed(detail) => formatter.write_str(detail),
        }
    }
}

impl std::error::Error for Stop {}

impl From<std::io::Error> for Stop {
    fn from(error: std::io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}
