//! The repositories of an organisation as the screens list them, each with the changeset its
//! `main` points at.

use std::fmt;

use crate::domain::organisation::listing::{Page, PageRequest};
use crate::domain::organisation::name::{OrganisationName, RepositoryName};
use crate::domain::organisation::principal::Caller;
use crate::domain::store::address::Address;
use crate::port::driven::ledger::changeset_log::ChangesetLogError;
use crate::port::driving::organisation::repositories::{RepositoriesError, RepositoryOverview};

/// A listed repository: what the screens show of it, and where its `main` points.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ListedRepository {
    /// The repository.
    pub repository: RepositoryOverview,
    /// The changeset its `main` points at; `None` before anything has landed.
    pub main: Option<Address>,
}

/// What the outside asks of the list of an organisation's repositories.
#[async_trait::async_trait]
pub trait RepositoryList: Send + Sync {
    /// A page of the repositories of `organisation` that `caller` may read, in name order; none
    /// of an organisation that does not exist. Nothing in the page tells that a repository was
    /// left out (ADR 0064).
    ///
    /// # Errors
    ///
    /// [`RepositoryListError::Repositories`] where the decision could not be made or the
    /// directory failed, and [`RepositoryListError::Log`] where a `main` could not be read.
    async fn repositories(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        request: &PageRequest<RepositoryName>,
    ) -> Result<Page<ListedRepository, RepositoryName>, RepositoryListError>;
}

/// Why the list was not read.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum RepositoryListError {
    /// The repositories were not read.
    Repositories(RepositoriesError),
    /// A repository's `main` was not read.
    Log(ChangesetLogError),
}

impl fmt::Display for RepositoryListError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Repositories(error) => write!(f, "{error}"),
            Self::Log(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for RepositoryListError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Repositories(error) => Some(error),
            Self::Log(error) => Some(error),
        }
    }
}

impl From<RepositoriesError> for RepositoryListError {
    fn from(error: RepositoriesError) -> Self {
        Self::Repositories(error)
    }
}

impl From<ChangesetLogError> for RepositoryListError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}
