//! The directory's purge: which deletions are past their retention, the claim that lets one
//! holder remove each, and the removal of what the metadata database holds for it (ADR 0072).
//!
//! A claim carries a token of its own, and only its holder renews it and removes under it: once
//! another has claimed the same thing, the earlier token is refused.
//!
//! Every removal is safe to repeat: a purge stopped between two of them is claimed again once its
//! lease lapses and finishes then.
//!
//! A repository is purged in two looks (ADR 0113): the first removes what it holds and records
//! when, and the second, once [`DueBefore::looked`] has reached that time, removes what came late
//! and then its own row.

use std::fmt;

use crate::domain::organisation::name::{OrganisationName, RepositoryName};
use crate::domain::organisation::repository::RepositoryId;

/// What a claim covers.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Condemned {
    /// A deleted repository.
    Repository {
        /// The repository, which scopes its rows and objects.
        repository: RepositoryId,
        /// The organisation that holds it.
        organisation: OrganisationName,
        /// Its name, which its images are named under.
        name: RepositoryName,
        /// Whether its first look is recorded, so that this claim is its second.
        looked: bool,
    },
    /// A deleted organisation whose last repository is purged.
    Organisation(OrganisationName),
}

impl fmt::Display for Condemned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Repository {
                repository,
                organisation,
                name,
                ..
            } => write!(f, "repository {repository} ({organisation}/{name})"),
            Self::Organisation(organisation) => write!(f, "organisation {organisation}"),
        }
    }
}

/// Tells one claim from every other, on the same thing or on another. A claim taken after this one
/// lapsed carries another token.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ClaimToken(u64);

impl ClaimToken {
    /// The token the directory stores as `value`.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// What the directory stores it as.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

/// What was claimed, and the token its holder shows.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Claim {
    /// What the claim covers.
    pub condemned: Condemned,
    /// The token of this claim.
    pub token: ClaimToken,
}

/// What a claim may take: what was done long enough ago, as of the claim.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DueBefore {
    /// The latest time of a deletion that is due.
    pub deletion: i64,
    /// The latest time of the last progress of an import that is abandoned.
    pub import_progress: i64,
    /// The latest time of a repository's first look after which its second is due.
    pub looked: i64,
}

/// Claims and removes deletions and abandoned imports. Once something has been claimed it can no
/// longer be undeleted, whether or not its purge then finishes; claiming a repository deleted with
/// its organisation, or a hidden one in it, ends the organisation's undeletion too.
///
/// A repository still hidden by its import (ADR 0071) is due once its organisation's deletion is,
/// since it can no longer be revealed, or once its import has recorded no progress since
/// [`DueBefore::import_progress`]. A claim ends the import: it can record no further progress and
/// its repository is not revealed. A repository whose first look is recorded is due once that look
/// is no later than [`DueBefore::looked`].
#[async_trait::async_trait]
pub trait DirectoryPurge: Send + Sync {
    /// Claims until `now + lease` one repository that is `due` and that no claim holds at `now`,
    /// or, where there is none, one organisation whose deletion is due and that holds no
    /// repository. One never claimed goes first, so a purge that keeps failing holds no other
    /// back. Times are seconds since 1970-01-01T00:00:00Z.
    ///
    /// # Errors
    ///
    /// [`DirectoryPurgeError::Backend`] where the directory did not answer.
    async fn claim(
        &self,
        due: DueBefore,
        now: i64,
        lease: i64,
    ) -> Result<Option<Claim>, DirectoryPurgeError>;

    /// Holds `claim` for `lease` seconds more, counted by the directory's own clock and not the
    /// caller's: a caller whose clock stood still or fell behind would otherwise write an expiry
    /// already past, which another worker may claim again while the caller holds on.
    ///
    /// # Errors
    ///
    /// [`DirectoryPurgeError::Backend`] where the directory did not answer, and
    /// [`DirectoryPurgeError::Lost`] where `claim` is no longer the one that holds what it covers.
    async fn renew(&self, claim: &Claim, lease: i64) -> Result<(), DirectoryPurgeError>;

    /// Removes a bounded number of the rows `repository` holds, its own row in the directory
    /// excepted, and returns how many; 0 once none is left. `token` is the claim's on it.
    ///
    /// # Errors
    ///
    /// [`DirectoryPurgeError::Backend`] where the rows could not be removed, and
    /// [`DirectoryPurgeError::Lost`] where `token` does not hold the repository, or it is no
    /// longer deleted or hidden.
    async fn remove_rows(
        &self,
        repository: RepositoryId,
        token: ClaimToken,
    ) -> Result<u64, DirectoryPurgeError>;

    /// Records that the first look at `repository` ended at `now`, and gives the claim up, so that
    /// the repository is claimed again once [`DueBefore::looked`] has reached `now`. `token` is the
    /// claim's on it.
    ///
    /// # Errors
    ///
    /// [`DirectoryPurgeError::Backend`] where the look could not be recorded, and
    /// [`DirectoryPurgeError::Lost`] as [`Self::remove_rows`] answers it.
    async fn record_look(
        &self,
        repository: RepositoryId,
        token: ClaimToken,
        now: i64,
    ) -> Result<(), DirectoryPurgeError>;

    /// Removes the repository's own row, which frees its name. `token` is the claim's on it.
    ///
    /// # Errors
    ///
    /// [`DirectoryPurgeError::Backend`] where the row could not be removed, as where rows of the
    /// repository are left, and [`DirectoryPurgeError::Lost`] as [`Self::remove_rows`] answers it.
    async fn remove_repository(
        &self,
        repository: RepositoryId,
        token: ClaimToken,
    ) -> Result<(), DirectoryPurgeError>;

    /// Removes the deleted organisation's members, grants and runner registrations, and then its
    /// row, which frees its name. `token` is the claim's on it.
    ///
    /// # Errors
    ///
    /// [`DirectoryPurgeError::Backend`] where the rows could not be removed, as where the
    /// organisation still holds a repository, and [`DirectoryPurgeError::Lost`] where `token` does
    /// not hold the organisation, or it is no longer deleted.
    async fn remove_organisation(
        &self,
        organisation: &OrganisationName,
        token: ClaimToken,
    ) -> Result<(), DirectoryPurgeError>;
}

/// Why the purge's directory did not answer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum DirectoryPurgeError {
    /// The backend failed; carries a description.
    Backend(String),
    /// The claim no longer holds what it covered: another was taken since, or it is removed or
    /// undeleted.
    Lost,
}

impl fmt::Display for DirectoryPurgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(description) => write!(f, "the directory's purge failed: {description}"),
            Self::Lost => f.write_str("the claim no longer holds what it covered"),
        }
    }
}

impl std::error::Error for DirectoryPurgeError {}
