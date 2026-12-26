//! Seals and opens job secrets under a key kept out of the store (ADR 0111): an OpenBao Transit
//! key or a key file. A sealed value opens only for the repository and name it was sealed for,
//! so that a value moved to another row does not open there.

use std::fmt;

use crate::domain::checks::secret::{Sealed, SecretName, SecretValue};
use crate::domain::organisation::repository::RepositoryId;

/// Seals and opens job secrets.
#[async_trait::async_trait]
pub trait SecretSealer: Send + Sync {
    /// `value` sealed for `repository`'s secret `name`.
    ///
    /// # Errors
    ///
    /// [`SealerError::Unavailable`] where the key cannot be reached.
    async fn seal(
        &self,
        repository: RepositoryId,
        name: &SecretName,
        value: &SecretValue,
    ) -> Result<Sealed, SealerError>;

    /// The value `sealed` holds, where it was sealed for `repository`'s secret `name`.
    ///
    /// # Errors
    ///
    /// [`SealerError::Unavailable`] where the key cannot be reached; [`SealerError::Unopened`]
    /// where `sealed` was not sealed under this key for that repository and name.
    async fn open(
        &self,
        repository: RepositoryId,
        name: &SecretName,
        sealed: &Sealed,
    ) -> Result<SecretValue, SealerError>;
}

/// Why nothing was sealed or opened. Neither variant carries a value.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SealerError {
    /// The key could not be reached; carries a description.
    Unavailable(String),
    /// The sealed value does not open under this key for this repository and name.
    Unopened,
}

impl fmt::Display for SealerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(description) => {
                write!(f, "the secrets' key cannot be reached: {description}")
            }
            Self::Unopened => f.write_str(
                "a sealed secret does not open under the configured key for its repository and name",
            ),
        }
    }
}

impl std::error::Error for SealerError {}
