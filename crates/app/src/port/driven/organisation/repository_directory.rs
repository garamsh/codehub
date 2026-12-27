//! The repository directory: the organisations and the repositories in them, and the identifier
//! each repository is known by inside the core.
//!
//! A deletion leaves a tombstone (ADR 0072): what is deleted is found by no lookup but the ones
//! that ask for deleted things, and keeps its name until it is purged.

use std::fmt;

use crate::domain::organisation::deletion::Deletion;
use crate::domain::organisation::description::Description;
use crate::domain::organisation::name::{OrganisationName, RepositoryName};
use crate::domain::organisation::principal::ChangedBy;
use crate::domain::organisation::repository::RepositoryId;

/// Holds the organisations and their repositories.
///
/// Where a deletion or its undoing waits for other changes of the organisation's permissions, who
/// makes it as an administrator is read again once it no longer waits, and it is refused with
/// [`DirectoryError::NotAnAdministrator`] where they are one no longer.
#[async_trait::async_trait]
pub trait RepositoryDirectory: Send + Sync {
    /// Creates the organisation `name`, by `by`.
    ///
    /// # Errors
    ///
    /// [`DirectoryError::OrganisationExists`] where `name` is taken, and
    /// [`DirectoryError::OrganisationDeleted`] where a deleted organisation holds it.
    async fn create_organisation(
        &self,
        name: &OrganisationName,
        by: &ChangedBy,
    ) -> Result<(), DirectoryError>;

    /// Creates the repository `repository` in `organisation` with the empty description and
    /// returns its identifier.
    ///
    /// # Errors
    ///
    /// As [`RepositoryDirectory::create_described_repository`].
    async fn create_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError> {
        self.create_described_repository(organisation, repository, &Description::default())
            .await
    }

    /// Creates the repository `repository` in `organisation` described by `description` and
    /// returns its identifier.
    ///
    /// # Errors
    ///
    /// [`DirectoryError::OrganisationNotFound`] where `organisation` does not exist,
    /// [`DirectoryError::OrganisationDeleted`] where it is deleted,
    /// [`DirectoryError::RepositoryExists`] where it already holds a repository of that name, and
    /// [`DirectoryError::RepositoryDeleted`] where a deleted repository holds the name.
    async fn create_described_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        description: &Description,
    ) -> Result<RepositoryId, DirectoryError>;

    /// Replaces the description of the repository `organisation`/`repository` with `description`
    /// and returns its identifier.
    ///
    /// # Errors
    ///
    /// [`DirectoryError::RepositoryNotFound`] where
    /// [`RepositoryDirectory::find_repository`] finds no such repository.
    async fn describe_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        description: &Description,
    ) -> Result<RepositoryId, DirectoryError>;

    /// Creates the repository `repository` in `organisation` hidden, and returns its identifier.
    /// A hidden repository holds its name and is found by no [`find_repository`], and no change
    /// of it is written to the outbox until [`reveal_repository`] (ADR 0071). Neither its deletion by
    /// name nor its organisation's reaches it.
    ///
    /// [`find_repository`]: RepositoryDirectory::find_repository
    /// [`reveal_repository`]: RepositoryDirectory::reveal_repository
    ///
    /// # Errors
    ///
    /// As [`RepositoryDirectory::create_repository`].
    async fn create_hidden_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError>;

    /// Records that the import writing the hidden `repository` has made progress now, which is
    /// what keeps it from being purged as abandoned. Creating it records the first.
    ///
    /// # Errors
    ///
    /// [`DirectoryError::Backend`] where the repository is not hidden, or its purge has started:
    /// the import must then stop.
    async fn record_import_progress(&self, repository: RepositoryId) -> Result<(), DirectoryError>;

    /// Makes the hidden `repository` visible and writes its creation to the outbox, in one step.
    /// A repository that is already visible is left as it is, and nothing is written.
    ///
    /// # Errors
    ///
    /// [`DirectoryError::OrganisationDeleted`] where the hidden repository's organisation is
    /// deleted, and [`DirectoryError::Backend`] where no repository has this identifier.
    async fn reveal_repository(&self, repository: RepositoryId) -> Result<(), DirectoryError>;

    /// The identifier of the repository `organisation`/`repository`.
    ///
    /// # Errors
    ///
    /// [`DirectoryError::RepositoryNotFound`] where there is no such repository, or it is
    /// hidden or deleted.
    async fn find_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError>;

    /// The repositories of `organisation` that [`RepositoryDirectory::find_repository`] finds,
    /// with their names, in name order; none where there is no such organisation.
    ///
    /// # Errors
    ///
    /// The directory's [`DirectoryError`].
    async fn repositories_of(
        &self,
        organisation: &OrganisationName,
    ) -> Result<Vec<(RepositoryName, RepositoryId)>, DirectoryError>;

    /// The entry of the repository `organisation`/`repository`.
    ///
    /// # Errors
    ///
    /// As [`RepositoryDirectory::find_repository`].
    async fn repository_entry(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryEntry, DirectoryError>;

    /// The entries of at most `count` repositories of `organisation` that
    /// [`RepositoryDirectory::find_repository`] finds, in name order, starting after the name
    /// `after` where it is given; none where there is no such organisation.
    ///
    /// # Errors
    ///
    /// The directory's [`DirectoryError`].
    async fn repository_entries(
        &self,
        organisation: &OrganisationName,
        after: Option<&RepositoryName>,
        count: usize,
    ) -> Result<Vec<RepositoryEntry>, DirectoryError>;

    /// At most `count` organisations that are not deleted, in name order, starting after the name
    /// `after` where it is given.
    ///
    /// # Errors
    ///
    /// The directory's [`DirectoryError`].
    async fn organisations(
        &self,
        after: Option<&OrganisationName>,
        count: usize,
    ) -> Result<Vec<OrganisationName>, DirectoryError>;

    /// Those of `names` that are organisations not deleted, in the order given.
    ///
    /// # Errors
    ///
    /// The directory's [`DirectoryError`].
    async fn live_organisations(
        &self,
        names: &[OrganisationName],
    ) -> Result<Vec<OrganisationName>, DirectoryError>;

    /// The organisation holding `repository` and the name it has there; `None` where no
    /// repository has this identifier or it is deleted.
    ///
    /// # Errors
    ///
    /// The directory's [`DirectoryError`].
    async fn names_of(
        &self,
        repository: RepositoryId,
    ) -> Result<Option<(OrganisationName, RepositoryName)>, DirectoryError>;

    /// The identifier of the deleted repository `organisation`/`repository` that can be undeleted
    /// on its own: one in an organisation that is not deleted.
    ///
    /// # Errors
    ///
    /// [`DirectoryError::RepositoryNotFound`] where there is no such repository.
    async fn find_deleted_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError>;

    /// Deletes the repository `organisation`/`repository` and returns its identifier. In one
    /// step, it records the tombstone, writes the deletion to the outbox and cancels the
    /// repository's unfinished jobs and runs.
    ///
    /// # Errors
    ///
    /// [`DirectoryError::RepositoryNotFound`] where there is no such repository, or it is deleted
    /// already.
    async fn delete_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        deletion: &Deletion,
    ) -> Result<RepositoryId, DirectoryError>;

    /// Removes the tombstone of the deleted repository `organisation`/`repository`, writes its
    /// creation to the outbox again and returns its identifier. The jobs and runs its deletion
    /// cancelled stay cancelled.
    ///
    /// # Errors
    ///
    /// [`DirectoryError::RepositoryNotFound`] where
    /// [`RepositoryDirectory::find_deleted_repository`] finds none.
    async fn undelete_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        by: &ChangedBy,
    ) -> Result<RepositoryId, DirectoryError>;

    /// Deletes the organisation `name` and, in the same step, each of its repositories not
    /// deleted already, as [`RepositoryDirectory::delete_repository`] does. Returns the
    /// repositories it deleted, in identifier order.
    ///
    /// # Errors
    ///
    /// [`DirectoryError::OrganisationNotFound`] where there is no such organisation, or it is
    /// deleted already.
    async fn delete_organisation(
        &self,
        name: &OrganisationName,
        deletion: &Deletion,
    ) -> Result<Vec<RepositoryId>, DirectoryError>;

    /// Removes the tombstone of the deleted organisation `name` and of the repositories deleted
    /// with it, writing each one's creation to the outbox again. Returns those repositories, in
    /// identifier order; one deleted before the organisation stays deleted.
    ///
    /// # Errors
    ///
    /// [`DirectoryError::OrganisationNotFound`] where there is no deleted organisation of this
    /// name.
    async fn undelete_organisation(
        &self,
        name: &OrganisationName,
        by: &ChangedBy,
    ) -> Result<Vec<RepositoryId>, DirectoryError>;
}

/// What the directory holds of a repository: its name, its identifier and its description.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RepositoryEntry {
    /// Its name in its organisation.
    pub name: RepositoryName,
    /// Its identifier.
    pub id: RepositoryId,
    /// Its description.
    pub description: Description,
}

/// Why the directory refused or did not answer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum DirectoryError {
    /// An organisation of this name exists.
    OrganisationExists(OrganisationName),
    /// No organisation has this name.
    OrganisationNotFound(OrganisationName),
    /// The organisation holds a repository of this name.
    RepositoryExists(OrganisationName, RepositoryName),
    /// The organisation holds no repository of this name.
    RepositoryNotFound(OrganisationName, RepositoryName),
    /// A deleted organisation holds the name until it is purged.
    OrganisationDeleted {
        /// The name.
        organisation: OrganisationName,
        /// When it was deleted, in seconds since 1970-01-01T00:00:00Z.
        deleted_at: i64,
    },
    /// A deleted repository holds the name until it is purged.
    RepositoryDeleted {
        /// The organisation.
        organisation: OrganisationName,
        /// The name.
        repository: RepositoryName,
        /// When it was deleted, in seconds since 1970-01-01T00:00:00Z.
        deleted_at: i64,
    },
    /// Who made the change as an administrator of the organisation is none.
    NotAnAdministrator,
    /// The directory's backend failed; carries a description.
    Backend(String),
}

impl fmt::Display for DirectoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OrganisationExists(name) => write!(f, "organisation {name} exists"),
            Self::OrganisationNotFound(name) => write!(f, "no organisation {name}"),
            Self::RepositoryExists(organisation, name) => {
                write!(f, "repository {organisation}/{name} exists")
            }
            Self::RepositoryNotFound(organisation, name) => {
                write!(f, "no repository {organisation}/{name}")
            }
            Self::OrganisationDeleted { organisation, .. } => {
                write!(f, "organisation {organisation} is deleted")
            }
            Self::RepositoryDeleted {
                organisation,
                repository,
                ..
            } => write!(f, "repository {organisation}/{repository} is deleted"),
            Self::NotAnAdministrator => {
                f.write_str("the caller no longer administers the organisation")
            }
            Self::Backend(description) => write!(f, "directory failed: {description}"),
        }
    }
}

impl std::error::Error for DirectoryError {}
