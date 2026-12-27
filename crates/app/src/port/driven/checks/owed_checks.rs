//! The checks a landing owes: an entry for each changeset landed on `main` whose checks are not
//! known to be queued (ADR 0076).
//!
//! The changeset log and a landing write an entry as `main` moves. Planning follows positions
//! (ADR 0129) and reads an entry only to know where to begin in a repository that has no
//! position; the entries are written for one more version, whose previous one still claims them.

use std::collections::BTreeSet;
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
    /// The changesets of `repository` that have an entry.
    ///
    /// # Errors
    ///
    /// [`OwedChecksError::Backend`] where the entries fail.
    async fn of(&self, repository: RepositoryId) -> Result<BTreeSet<Address>, OwedChecksError>;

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
