//! What a landing reads and writes of the ledger: its first step and its fourth (ADR 0115, "A
//! landing"), each one round trip.

use crate::domain::digest::CommitName;
use crate::domain::field::{Count, Text};
use crate::domain::landing::{Grounds, Landed, Landing};

use super::ledger::{Attempt, LedgerError};

/// What a landing's first step asks about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    /// The attempt: who asks, and the id they gave it.
    pub attempt: Attempt,
    /// The repository.
    pub repository: Count,
    /// The organisation it is in, whose permissions are read.
    pub organisation: Text,
}

/// What came of a landing's fourth step. Only [`Outcome::Landed`] changed anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// `main` moved, now or when the attempt was made before.
    Landed(Landed),
    /// `main` is elsewhere than the landing read: where it is.
    Moved(Option<CommitName>),
    /// Something else the judgment rested on is not as it was read.
    Changed(Changed),
    /// The store's hold on the commit had ended.
    Expired,
}

/// What a judgment rested on, other than where `main` points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Changed {
    /// The term, or the database's timeline.
    Term,
    /// The repository's rules.
    Rules,
    /// The permissions used, or whether the repository is there.
    Permissions,
}

/// The ledger's part of a landing.
#[async_trait::async_trait]
pub trait Landings: Send + Sync {
    /// Reads what a landing is judged on, in one snapshot, and what its attempt did if it landed
    /// before. Where the database is no longer the one the term was taken in, a takeover is
    /// recorded first.
    ///
    /// # Errors
    ///
    /// [`LedgerError::AttemptReused`] for an attempt that did something other than land,
    /// [`LedgerError::Exhausted`] or [`LedgerError::Backend`].
    async fn grounds(&self, asked: &Asked) -> Result<Grounds, LedgerError>;

    /// Records `landing` and moves `main` to it in one transaction, where everything it rests on
    /// is still as it was read, with a move for what moved `main` without a record. It takes the
    /// locks of ADR 0115 first, so a permission being taken away is waited for and then seen. A
    /// call whose outcome was lost is made again, and gets it by the attempt.
    ///
    /// # Errors
    ///
    /// [`LedgerError::AttemptReused`] for an attempt that did something else,
    /// [`LedgerError::Nobodys`], [`LedgerError::Unlisted`], [`LedgerError::Exhausted`],
    /// [`LedgerError::Backend`], or [`LedgerError::Unknown`], after which asking again with the
    /// attempt says what came of it.
    async fn land(&self, attempt: Attempt, landing: &Landing) -> Result<Outcome, LedgerError>;

    /// The position of the move of `main` in `repository` that `commit` arrived with, which a
    /// revert of it names; none where `main` moved to it without a record.
    ///
    /// # Errors
    ///
    /// [`LedgerError::Backend`].
    async fn arrived_at(
        &self,
        repository: Count,
        commit: &CommitName,
    ) -> Result<Option<Count>, LedgerError>;
}
