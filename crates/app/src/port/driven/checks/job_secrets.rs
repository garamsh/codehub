//! The job secrets of each repository, as sealed values by name (ADR 0095, ADR 0111). The store
//! holds no value in clear and opens none.

use std::fmt;

use crate::domain::checks::secret::{
    ListedSecret, REPOSITORY_SECRET_BYTES_LIMIT, REPOSITORY_SECRET_COUNT_LIMIT, Sealed, SecretName,
};
use crate::domain::organisation::repository::RepositoryId;

/// Holds each repository's sealed job secrets.
#[async_trait::async_trait]
pub trait JobSecrets: Send + Sync {
    /// Keeps `sealed` as `repository`'s secret `name`, replacing the one held under that name,
    /// with `size`, the bytes its value takes in a command's environment
    /// ([`crate::domain::checks::secret::environment_size`]), and the time by the store's own
    /// clock as when it was set. Concurrent calls for one repository
    /// are judged one after the other, so that together they pass no limit.
    ///
    /// # Errors
    ///
    /// [`JobSecretsError::Full`], changing nothing, where `repository` would then hold more than
    /// [`REPOSITORY_SECRET_COUNT_LIMIT`] secrets or their sizes would add up to more than
    /// [`REPOSITORY_SECRET_BYTES_LIMIT`]; [`JobSecretsError::Backend`].
    async fn put(
        &self,
        repository: RepositoryId,
        name: &SecretName,
        sealed: &Sealed,
        size: usize,
    ) -> Result<(), JobSecretsError>;

    /// Removes `repository`'s secret `name`; false where it held none of that name.
    ///
    /// # Errors
    ///
    /// [`JobSecretsError::Backend`].
    async fn remove(
        &self,
        repository: RepositoryId,
        name: &SecretName,
    ) -> Result<bool, JobSecretsError>;

    /// Every secret of `repository` with its sealed value, in name order.
    ///
    /// # Errors
    ///
    /// [`JobSecretsError::Backend`].
    async fn sealed(
        &self,
        repository: RepositoryId,
    ) -> Result<Vec<(SecretName, Sealed)>, JobSecretsError>;

    /// `repository`'s secrets without their values, in name order.
    ///
    /// # Errors
    ///
    /// [`JobSecretsError::Backend`].
    async fn listed(&self, repository: RepositoryId) -> Result<Vec<ListedSecret>, JobSecretsError>;
}

/// Why the job secrets did not answer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum JobSecretsError {
    /// The repository would hold more secrets, or more bytes of them, than it may.
    Full,
    /// The backend failed; carries a description that names no value.
    Backend(String),
}

impl fmt::Display for JobSecretsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => write!(
                f,
                "a repository holds at most {REPOSITORY_SECRET_COUNT_LIMIT} job secrets, of at \
                 most {REPOSITORY_SECRET_BYTES_LIMIT} bytes together"
            ),
            Self::Backend(description) => write!(f, "job secrets failed: {description}"),
        }
    }
}

impl std::error::Error for JobSecretsError {}
