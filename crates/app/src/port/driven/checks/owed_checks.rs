//! The checks a landing owes: an entry for each changeset landed on `main` whose checks are not
//! known to be queued (ADR 0076).
//!
//! The changeset log writes an entry in the swap that lands the changeset. This port is how the
//! entries are taken: an entry is claimed under a lease, so that no row lock is held while its
//! checks are queued, and deleted once they are. Every operation that depends on time takes it in
//! seconds since 1970-01-01T00:00:00Z.

use std::fmt;

use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;

/// The checks of `changeset` in `repository`, which may not have been queued.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct OwedCheck {
    /// The repository the changeset landed in.
    pub repository: RepositoryId,
    /// The landed changeset.
    pub changeset: Address,
}

/// Holds the entries.
#[async_trait::async_trait]
pub trait OwedChecks: Send + Sync {
    /// Claims for `lease` seconds from `now` the oldest entry written at `written_before` or
    /// earlier that is under no unexpired lease. `None` where there is none.
    ///
    /// # Errors
    ///
    /// [`OwedChecksError::Backend`] where the entries fail; nothing is then claimed.
    async fn claim(
        &self,
        now: i64,
        written_before: i64,
        lease: i64,
    ) -> Result<Option<OwedCheck>, OwedChecksError>;

    /// Deletes the entry of `owed`, whose checks are queued. Deleting an entry that is not there
    /// is not an error.
    ///
    /// # Errors
    ///
    /// [`OwedChecksError::Backend`] where the entries fail.
    async fn delete(&self, owed: OwedCheck) -> Result<(), OwedChecksError>;
}

/// Why the entries did not answer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum OwedChecksError {
    /// The backend failed; carries a description.
    Backend(String),
}

impl fmt::Display for OwedChecksError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(description) => write!(f, "owed checks failed: {description}"),
        }
    }
}

impl std::error::Error for OwedChecksError {}
