//! What an artifact registry holds under a repository, as the repository's purge removes it
//! (ADR 0097). The port knows no format: which artifacts there are, and how the registry is asked
//! and authorised, are the adapter's.

use std::fmt;

use crate::domain::name::{OrganisationName, RepositoryName};

/// Removes what a registry holds under a repository.
#[async_trait::async_trait]
pub trait RepositoryImages: Send + Sync {
    /// Removes every image named under the repository `<organisation>/<repository>`. Safe to
    /// repeat: what is already gone is no error, and a repository that holds nothing succeeds.
    ///
    /// # Errors
    ///
    /// [`RepositoryImagesError::Backend`] where the registry did not remove all of it; what it
    /// did remove stays removed.
    async fn purge_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<(), RepositoryImagesError>;
}

/// Why a repository's images were not removed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum RepositoryImagesError {
    /// The registry failed; carries a description.
    Backend(String),
}

impl fmt::Display for RepositoryImagesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(description) => write!(f, "the image registry failed: {description}"),
        }
    }
}

impl std::error::Error for RepositoryImagesError {}
