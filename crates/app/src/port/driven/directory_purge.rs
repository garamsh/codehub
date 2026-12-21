//! The directory's purge: which deletions are past their retention, the claim that lets one
//! holder remove each, and the removal of what the metadata database holds for it (ADR 0072).
//!
//! Every removal is safe to repeat: a purge stopped between two of them is claimed again once its
//! lease lapses and finishes then.

use std::fmt;

use crate::domain::name::{OrganisationName, RepositoryName};
use crate::domain::repository::RepositoryId;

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
            } => write!(f, "repository {repository} ({organisation}/{name})"),
            Self::Organisation(organisation) => write!(f, "organisation {organisation}"),
        }
    }
}

/// What a claim may take: what was done long enough ago, as of the claim.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DueBefore {
    /// The latest time of a deletion that is due.
    pub deletion: i64,
    /// The latest time of the last progress of an import that is abandoned.
    pub import_progress: i64,
}

/// Claims and removes deletions and abandoned imports. Once something has been claimed it can no
/// longer be undeleted, whether or not its purge then finishes; claiming a repository deleted with
/// its organisation, or a hidden one in it, ends the organisation's undeletion too.
///
/// A repository still hidden by its import (ADR 0071) is due once its organisation's deletion is,
/// since it can no longer be revealed, or once its import has recorded no progress since
/// [`DueBefore::import_progress`]. A claim ends the import: it can record no further progress and
/// its repository is not revealed.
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
    ) -> Result<Option<Condemned>, DirectoryPurgeError>;

    /// Holds the claim on `condemned` until `until`.
    ///
    /// # Errors
    ///
    /// [`DirectoryPurgeError::Backend`] where the directory did not answer, and
    /// [`DirectoryPurgeError::Gone`] where another holder of a lapsed claim has removed
    /// `condemned` since, so that its name may be in use again.
    async fn renew(&self, condemned: &Condemned, until: i64) -> Result<(), DirectoryPurgeError>;

    /// Removes a bounded number of the rows `repository` holds, its own row in the directory
    /// excepted, and returns how many; 0 once none is left.
    ///
    /// # Errors
    ///
    /// [`DirectoryPurgeError::Backend`] where the rows could not be removed.
    async fn remove_rows(&self, repository: RepositoryId) -> Result<u64, DirectoryPurgeError>;

    /// Removes the own row of a deleted repository, or of a hidden one that was claimed, which
    /// frees its name. Any other repository, and one already removed, are left as they are.
    ///
    /// # Errors
    ///
    /// [`DirectoryPurgeError::Backend`] where the row could not be removed, as where rows of the
    /// repository are left.
    async fn remove_repository(&self, repository: RepositoryId) -> Result<(), DirectoryPurgeError>;

    /// Removes the deleted organisation's members, grants and runner registrations, and then its
    /// row, which frees its name. A live organisation, and one already removed, are left as they
    /// are.
    ///
    /// # Errors
    ///
    /// [`DirectoryPurgeError::Backend`] where the rows could not be removed, as where the
    /// organisation still holds a repository.
    async fn remove_organisation(
        &self,
        organisation: &OrganisationName,
    ) -> Result<(), DirectoryPurgeError>;
}

/// Why the purge's directory did not answer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum DirectoryPurgeError {
    /// The backend failed; carries a description.
    Backend(String),
    /// What the claim was on is already removed.
    Gone,
}

impl fmt::Display for DirectoryPurgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(description) => write!(f, "the directory's purge failed: {description}"),
            Self::Gone => f.write_str("what the claim was on is already removed"),
        }
    }
}

impl std::error::Error for DirectoryPurgeError {}
