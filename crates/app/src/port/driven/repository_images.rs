//! A repository's images in the image registry, as its purge removes them (ADR 0073).
//!
//! The registry authorises these calls as it does any client's, by a token: the application
//! issues it and passes it in.

use std::fmt;

use crate::domain::name::{OrganisationName, RepositoryName};

/// Finds and removes the images named under a repository, `<organisation>/<repository>/`.
#[async_trait::async_trait]
pub trait RepositoryImages: Send + Sync {
    /// The image names the registry's catalogue lists under the repository. `token` allows
    /// reading the catalogue.
    ///
    /// # Errors
    ///
    /// [`RepositoryImagesError::Backend`] where the registry did not answer.
    async fn names(
        &self,
        token: &str,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<Vec<String>, RepositoryImagesError>;

    /// Deletes by digest every manifest a tag of the image `name` points at. `token` allows
    /// pulling and deleting `name`. A name or manifest already gone is no error.
    ///
    /// # Errors
    ///
    /// [`RepositoryImagesError::Backend`] where the registry did not answer.
    async fn delete_manifests(&self, token: &str, name: &str) -> Result<(), RepositoryImagesError>;

    /// Removes a bounded number of the objects the registry stores for the names under the
    /// repository, and returns how many; 0 once none is left.
    ///
    /// # Errors
    ///
    /// [`RepositoryImagesError::Backend`] where the registry's storage did not answer.
    async fn remove_stored(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<u64, RepositoryImagesError>;
}

/// Why a repository's images were not found or removed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum RepositoryImagesError {
    /// The registry or its storage failed; carries a description.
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
