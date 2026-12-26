//! Repositories: organisations and the repositories in them, created, looked up, deleted and
//! undeleted.

use std::fmt;

use crate::domain::organisation::name::{OrganisationName, RepositoryName};
use crate::domain::organisation::principal::Caller;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::organisation::timestamp::rfc3339;
use crate::port::driven::organisation::membership::MembershipError;
use crate::port::driven::organisation::repository_directory::DirectoryError;
use crate::port::driving::organisation::AccessError;

/// What the outside asks of the application's organisations and repositories.
#[async_trait::async_trait]
pub trait Repositories: Send + Sync {
    /// Creates the organisation `name`; where codehub administers members, `caller` becomes its
    /// admin.
    ///
    /// # Errors
    ///
    /// [`RepositoriesError::Directory`] with [`DirectoryError::OrganisationExists`] where `name`
    /// is taken, and [`RepositoriesError::NameHeld`] where a deleted organisation holds it.
    async fn create_organisation(
        &self,
        caller: &Caller,
        name: &OrganisationName,
    ) -> Result<(), RepositoriesError>;

    /// Creates the repository `repository` in `organisation` and returns its identifier.
    ///
    /// # Errors
    ///
    /// [`RepositoriesError::Access`] where `caller` may not create repositories in
    /// `organisation`, which holds for an organisation that does not exist where codehub
    /// administers members; [`RepositoriesError::Directory`] with
    /// [`DirectoryError::RepositoryExists`] where it already holds a repository of that name, and
    /// with [`DirectoryError::OrganisationNotFound`] where it does not exist and `caller` may not
    /// create it; [`RepositoriesError::NameHeld`] where a deleted repository holds the name or
    /// `organisation` is deleted.
    async fn create_repository(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, RepositoriesError>;

    /// The identifier of the repository `organisation`/`repository`.
    ///
    /// # Errors
    ///
    /// [`RepositoriesError::Directory`] with [`DirectoryError::RepositoryNotFound`] where there is
    /// no such repository, or `caller` holds no read on it.
    async fn find_repository(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, RepositoriesError>;

    /// Deletes the repository `organisation`/`repository` at `now`, in seconds since
    /// 1970-01-01T00:00:00Z, and returns when its purge is due (ADR 0072).
    ///
    /// # Errors
    ///
    /// [`RepositoriesError::Directory`] with [`DirectoryError::RepositoryNotFound`] where there is
    /// no such repository, or `caller` may neither delete nor read it, and
    /// [`RepositoriesError::Access`] where `caller` may read it and not delete it.
    async fn delete_repository(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        now: i64,
    ) -> Result<i64, RepositoriesError>;

    /// Undeletes the repository `organisation`/`repository` and returns its identifier.
    ///
    /// # Errors
    ///
    /// As [`Repositories::delete_repository`], where "no such repository" is no deleted one that
    /// can be undeleted on its own.
    async fn undelete_repository(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, RepositoriesError>;

    /// Deletes the organisation `name` and its repositories at `now`, and returns when their
    /// purge is due.
    ///
    /// # Errors
    ///
    /// [`RepositoriesError::Access`] where `caller` may not delete it, and
    /// [`RepositoriesError::Directory`] with [`DirectoryError::OrganisationNotFound`] where there
    /// is no such organisation.
    async fn delete_organisation(
        &self,
        caller: &Caller,
        name: &OrganisationName,
        now: i64,
    ) -> Result<i64, RepositoriesError>;

    /// Undeletes the organisation `name` and the repositories deleted with it.
    ///
    /// # Errors
    ///
    /// As [`Repositories::delete_organisation`], where "no such organisation" is no deleted one.
    async fn undelete_organisation(
        &self,
        caller: &Caller,
        name: &OrganisationName,
    ) -> Result<(), RepositoriesError>;
}

/// Why the organisations and repositories did not do what they were asked.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum RepositoriesError {
    /// The caller may not do it.
    Access(AccessError),
    /// The directory refused or failed.
    Directory(DirectoryError),
    /// Something deleted holds the name until it is purged.
    NameHeld {
        /// What holds it, as the directory refused it.
        held: DirectoryError,
        /// When the purge is due, in seconds since 1970-01-01T00:00:00Z.
        purge_at: i64,
    },
    /// Membership failed while the creator was made admin.
    Membership(MembershipError),
}

impl fmt::Display for RepositoriesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Access(error) => write!(f, "{error}"),
            Self::Directory(error) => write!(f, "{error}"),
            Self::Membership(error) => write!(f, "{error}"),
            Self::NameHeld { held, purge_at } => write!(
                f,
                "{held}; the name is held until its purge, due {}",
                rfc3339(*purge_at)
            ),
        }
    }
}

impl std::error::Error for RepositoriesError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Access(error) => Some(error),
            Self::Directory(error) | Self::NameHeld { held: error, .. } => Some(error),
            Self::Membership(error) => Some(error),
        }
    }
}

impl From<AccessError> for RepositoriesError {
    fn from(error: AccessError) -> Self {
        Self::Access(error)
    }
}

impl From<DirectoryError> for RepositoriesError {
    fn from(error: DirectoryError) -> Self {
        Self::Directory(error)
    }
}

impl From<MembershipError> for RepositoriesError {
    fn from(error: MembershipError) -> Self {
        Self::Membership(error)
    }
}
