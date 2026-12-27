//! Why a command failed, and the exit code that says so.

use std::fmt;
use std::io;

use crate::wire::Problem;

/// The exit code for a failure no other code names.
pub const EXIT_OTHER: u8 = 1;
/// The exit code for a command used wrongly.
pub const EXIT_USAGE: u8 = 2;
/// The exit code for no login, or a token the server refused.
pub const EXIT_NOT_LOGGED_IN: u8 = 3;
/// The exit code for a landing the server rejected.
pub const EXIT_LANDING_REJECTED: u8 = 4;
/// The exit code for `checks --wait` ending with a blocking check that did not pass, or timing out.
pub const EXIT_CHECKS_NOT_PASSED: u8 = 4;
/// The exit code for a write the server refused because a precondition it carried no longer held
/// (ADR 0103). It shares 4 with a rejected landing; the verb tells them apart.
pub const EXIT_PRECONDITION_FAILED: u8 = 4;
/// The exit code for an operation other than landing that was denied or found nothing.
pub const EXIT_DENIED: u8 = 5;

/// The exit code of `run` where the command ended but a write was denied.
pub const EXIT_RUN_WRITE_DENIED: u8 = 122;
/// The exit code of `run` where the command ended but the workspace moved or its instance closed.
pub const EXIT_RUN_CONFLICT: u8 = 123;
/// The exit code of `run` where the run timed out or was cancelled.
pub const EXIT_RUN_STOPPED: u8 = 124;
/// The exit code of `run` where a failure came before the command could run.
pub const EXIT_RUN_NOT_STARTED: u8 = 125;
/// The exit code of `run` where something failed after the command started.
pub const EXIT_RUN_LOST: u8 = 126;

/// What a failed command reports; each variant carries the text to print.
#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    /// The command was used wrongly, as a view verb outside a view.
    Usage(String),
    /// There is no login, or the server answered 401.
    NotLoggedIn(String),
    /// A landing was answered 409 or 403.
    LandingRejected(String),
    /// `checks --wait` ended with a blocking check that did not pass, or timed out.
    ChecksNotPassed(String),
    /// A write that carried preconditions was answered 409: one no longer held (ADR 0103).
    PreconditionFailed(String),
    /// Any other operation was answered 403 or 404.
    Denied(String),
    /// Anything else.
    Other(String),
    /// A `run` that ends with `code`: the command's own, or one of 122 to 126. Where `message` is
    /// absent `ch` has reported it already.
    Run {
        /// The exit code.
        code: u8,
        /// What to print, where `ch` has not.
        message: Option<String>,
    },
}

/// The operation a request belongs to, which decides how 403 is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    /// Landing a draft.
    Land,
    /// A write that carries preconditions (ADR 0103).
    ConditionalWrite,
    /// Any other operation.
    Other,
}

impl Failure {
    /// The failure the server's answer `status` with `problem` means for `operation`.
    #[must_use]
    pub fn from_problem(operation: Operation, status: u16, problem: &Problem) -> Self {
        let mut message = problem.detail.clone();
        for path in &problem.paths {
            message.push('\n');
            message.push_str(path);
        }
        match (operation, status) {
            (_, 401) => Self::NotLoggedIn(message),
            (Operation::Land, 403 | 409) => Self::LandingRejected(message),
            (Operation::ConditionalWrite, 409) => Self::PreconditionFailed(message),
            (_, 403 | 404) => Self::Denied(message),
            (_, _) => Self::Other(message),
        }
    }

    /// The process exit code.
    #[must_use]
    pub const fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) => EXIT_USAGE,
            Self::NotLoggedIn(_) => EXIT_NOT_LOGGED_IN,
            Self::LandingRejected(_) => EXIT_LANDING_REJECTED,
            Self::ChecksNotPassed(_) => EXIT_CHECKS_NOT_PASSED,
            Self::PreconditionFailed(_) => EXIT_PRECONDITION_FAILED,
            Self::Denied(_) => EXIT_DENIED,
            Self::Other(_) => EXIT_OTHER,
            Self::Run { code, .. } => *code,
        }
    }

    /// Whether `ch` has reported the failure already, so that nothing is left to print.
    #[must_use]
    pub const fn reported(&self) -> bool {
        matches!(self, Self::Run { message: None, .. })
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(message)
            | Self::NotLoggedIn(message)
            | Self::LandingRejected(message)
            | Self::ChecksNotPassed(message)
            | Self::PreconditionFailed(message)
            | Self::Denied(message)
            | Self::Other(message)
            | Self::Run {
                message: Some(message),
                ..
            } => f.write_str(message),
            Self::Run { message: None, .. } => Ok(()),
        }
    }
}

impl std::error::Error for Failure {}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Other(error.to_string())
    }
}

impl From<reqwest::Error> for Failure {
    /// A transport failure, without the URL, which may carry a signature.
    fn from(error: reqwest::Error) -> Self {
        Self::Other(error.without_url().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn problem(status: u16, paths: &[&str]) -> Problem {
        Problem {
            kind: "about:blank".to_owned(),
            title: String::new(),
            status,
            detail: "refused".to_owned(),
            paths: paths.iter().map(|path| (*path).to_owned()).collect(),
            answer: None,
            attempt: None,
        }
    }

    /// A conditional write answered 409 failed its precondition: exit 4, naming the path; the
    /// same 409 on another write stays exit 1, and a 403 or 404 on either stays exit 5 (ADR 0103).
    #[test]
    fn reads_409_on_a_conditional_write_as_a_failed_precondition() {
        let failed =
            Failure::from_problem(Operation::ConditionalWrite, 409, &problem(409, &["a.txt"]));
        assert_eq!(
            failed,
            Failure::PreconditionFailed("refused\na.txt".to_owned())
        );
        assert_eq!(failed.exit_code(), 4);

        let plain = Failure::from_problem(Operation::Other, 409, &problem(409, &["a.txt"]));
        assert_eq!(plain.exit_code(), EXIT_OTHER);
        for status in [403, 404] {
            let denied =
                Failure::from_problem(Operation::ConditionalWrite, status, &problem(status, &[]));
            assert_eq!(denied.exit_code(), EXIT_DENIED, "{status}");
        }
        assert_eq!(
            Failure::from_problem(Operation::ConditionalWrite, 401, &problem(401, &[])).exit_code(),
            EXIT_NOT_LOGGED_IN
        );
    }
}
