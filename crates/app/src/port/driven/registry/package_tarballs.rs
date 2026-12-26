//! The tarballs of npm packages (ADR 0109): each under its repository and the SHA-512 digest of its
//! bytes, so two publications of one version never write one key.

use std::fmt;

use crate::domain::organisation::repository::RepositoryId;
use crate::domain::registry::package::TarballDigest;

/// Holds each repository's package tarballs, each under the digest of its bytes.
#[async_trait::async_trait]
pub trait PackageTarballs: Send + Sync {
    /// Stores `bytes`, whose digest is `digest`, under `repository`. Storing the same bytes again
    /// is no error.
    ///
    /// # Errors
    ///
    /// The store's [`PackageTarballsError`].
    async fn put(
        &self,
        repository: RepositoryId,
        digest: &TarballDigest,
        bytes: Vec<u8>,
    ) -> Result<(), PackageTarballsError>;

    /// The bytes stored under `repository` and `digest`.
    ///
    /// # Errors
    ///
    /// [`PackageTarballsError::NotFound`] where nothing is stored there.
    async fn get(
        &self,
        repository: RepositoryId,
        digest: &TarballDigest,
    ) -> Result<Vec<u8>, PackageTarballsError>;

    /// Removes a bounded number of the repository's tarballs, for its purge, and returns how
    /// many; 0 once none is left.
    ///
    /// # Errors
    ///
    /// The store's [`PackageTarballsError`].
    async fn remove_batch(&self, repository: RepositoryId) -> Result<u64, PackageTarballsError>;
}

/// Why the tarball store did not answer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PackageTarballsError {
    /// Nothing is stored there.
    NotFound,
    /// The store's backend failed; carries a description.
    Backend(String),
}

impl fmt::Display for PackageTarballsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("no tarball is stored there"),
            Self::Backend(description) => write!(f, "the tarball store failed: {description}"),
        }
    }
}

impl std::error::Error for PackageTarballsError {}
