//! A repository's job secrets as their administrators see them (ADR 0095, ADR 0111): set,
//! replaced, removed and listed by name under the `secrets` action. No operation answers a value.

use std::fmt;

use crate::domain::access::principal::Caller;
use crate::domain::checks::secret::{SecretName, SecretValue};
use crate::domain::tenancy::repository::RepositoryId;
use crate::port::driven::checks::job_secrets::JobSecretsError;
use crate::port::driven::checks::secret_sealer::SealerError;
use crate::port::driving::access::AccessError;

/// Administers job secrets. Each operation refuses a caller a bot acts for before asking anything,
/// then asks `read` on the repository, answering a repository the caller may not read as not
/// found, and then `secrets` on it.
#[async_trait::async_trait]
pub trait Secrets: Send + Sync {
    /// Seals `value` and keeps it as `repository`'s secret `name`, replacing the one held.
    ///
    /// # Errors
    ///
    /// [`SecretsError::Acting`] and [`SecretsError::Access`] as the trait says;
    /// [`SecretsError::Disabled`] where no key is configured; [`SecretsError::Full`] where the
    /// repository would hold more secrets, or more bytes of them, than it may;
    /// [`SecretsError::Sealer`] and [`SecretsError::Store`].
    async fn set(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        name: &SecretName,
        value: SecretValue,
    ) -> Result<(), SecretsError>;

    /// Removes `repository`'s secret `name`.
    ///
    /// # Errors
    ///
    /// [`SecretsError::Acting`] and [`SecretsError::Access`] as the trait says;
    /// [`SecretsError::NotFound`] where it holds none of that name; [`SecretsError::Store`].
    async fn remove(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        name: &SecretName,
    ) -> Result<(), SecretsError>;

    /// The names of `repository`'s secrets, in name order.
    ///
    /// # Errors
    ///
    /// [`SecretsError::Acting`] and [`SecretsError::Access`] as the trait says;
    /// [`SecretsError::Store`].
    async fn list(
        &self,
        caller: &Caller,
        repository: RepositoryId,
    ) -> Result<Vec<SecretName>, SecretsError>;
}

/// Why a job secret was not set, removed or listed. No variant carries a value.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SecretsError {
    /// A bot acts for the caller. Until a bot token's scopes are checked, a bot would act with
    /// all its principal's grants, so it administers no job secrets (issue #474).
    Acting,
    /// The repository could not be read, or `secrets` was denied on it.
    Access(AccessError),
    /// No key to seal with is configured, so secrets cannot be set (issue #447 item 23).
    Disabled,
    /// The repository would hold more secrets, or more bytes of them, than it may.
    Full,
    /// The repository holds no secret of that name.
    NotFound(SecretName),
    /// The value could not be sealed.
    Sealer(SealerError),
    /// The store failed.
    Store(JobSecretsError),
}

impl fmt::Display for SecretsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Acting => f.write_str("a bot does not administer job secrets"),
            Self::Access(error) => write!(f, "{error}"),
            Self::Disabled => f.write_str("no key to seal job secrets with is configured"),
            Self::Full => write!(f, "{}", JobSecretsError::Full),
            Self::NotFound(name) => write!(f, "no job secret {name}"),
            Self::Sealer(error) => write!(f, "{error}"),
            Self::Store(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for SecretsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Access(error) => Some(error),
            Self::Sealer(error) => Some(error),
            Self::Store(error) => Some(error),
            Self::Acting | Self::Disabled | Self::Full | Self::NotFound(_) => None,
        }
    }
}

impl From<AccessError> for SecretsError {
    fn from(error: AccessError) -> Self {
        Self::Access(error)
    }
}

impl From<JobSecretsError> for SecretsError {
    fn from(error: JobSecretsError) -> Self {
        match error {
            JobSecretsError::Full => Self::Full,
            JobSecretsError::Backend(_) => Self::Store(error),
        }
    }
}

impl From<SealerError> for SecretsError {
    fn from(error: SealerError) -> Self {
        Self::Sealer(error)
    }
}
