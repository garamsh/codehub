//! How far along `main` the checks of each repository are planned (ADR 0129).
//!
//! A position names the last changeset on `main` whose checks are queued. Nothing but the checks
//! writes it: a landing moves `main`, and whoever plans follows from the position to where `main`
//! is. Every operation that depends on time takes it in seconds since 1970-01-01T00:00:00Z.

use std::fmt;

use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;

/// A repository whose `main` is not where its checks are planned to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Behind {
    /// The repository.
    pub repository: RepositoryId,
    /// The last changeset planned; `None` where none of the repository's has a position yet.
    pub planned: Option<Address>,
    /// Where `main` is.
    pub main: Address,
}

/// Holds the positions.
#[async_trait::async_trait]
pub trait CheckPositions: Send + Sync {
    /// Claims for `lease` seconds from `now` a repository whose `main` is not at its position and
    /// that is under no unexpired claim, taking the one claimed longest ago first. `None` where
    /// there is none.
    ///
    /// # Errors
    ///
    /// [`CheckPositionsError::Backend`] where the positions fail; nothing is then claimed.
    async fn claim(&self, now: i64, lease: i64) -> Result<Option<Behind>, CheckPositionsError>;

    /// Moves the position of `repository` from `expected` to `planned`, a changeset that arrived
    /// with the ledger's move at `ledger_position` where the ledger records one, and keeps the
    /// repository claimed until `lease_expires_at`. Returns whether the position was at
    /// `expected`; where it was not, nothing changes.
    ///
    /// # Errors
    ///
    /// [`CheckPositionsError::Backend`] where the positions fail.
    async fn advance(
        &self,
        repository: RepositoryId,
        expected: Option<Address>,
        planned: Address,
        ledger_position: Option<i64>,
        lease_expires_at: i64,
    ) -> Result<bool, CheckPositionsError>;

    /// The last changeset of `repository` planned; `None` where it has no position yet.
    ///
    /// # Errors
    ///
    /// [`CheckPositionsError::Backend`] where the positions fail.
    async fn planned(
        &self,
        repository: RepositoryId,
    ) -> Result<Option<Address>, CheckPositionsError>;

    /// Ends the claim on `repository`, which can then be claimed at once.
    ///
    /// # Errors
    ///
    /// [`CheckPositionsError::Backend`] where the positions fail.
    async fn release(&self, repository: RepositoryId) -> Result<(), CheckPositionsError>;
}

/// Why the positions did not answer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum CheckPositionsError {
    /// The backend failed; carries a description.
    Backend(String),
}

impl fmt::Display for CheckPositionsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(description) => write!(f, "check positions failed: {description}"),
        }
    }
}

impl std::error::Error for CheckPositionsError {}
