//! What the provider reads of the people its grants name and the attempts it counts, both of which
//! the people's store keeps.

use std::fmt;

use crate::domain::people::attempt::{AttemptKey, AttemptLimit};
use crate::domain::people::person::PersonName;
use crate::domain::provider::id::Subject;

/// The people the provider's grants name, and the attempts counted beside them.
#[async_trait::async_trait]
pub trait Directory: Send + Sync {
    /// Whether the person named `subject` is suspended; `false` for a subject no person has.
    ///
    /// # Errors
    ///
    /// [`DirectoryError`] where the store fails.
    async fn suspended(&self, subject: &Subject) -> Result<bool, DirectoryError>;

    /// The name of the person named `subject`; `None` for a subject no person has.
    ///
    /// # Errors
    ///
    /// [`DirectoryError`] where the store fails.
    async fn name(&self, subject: &Subject) -> Result<Option<PersonName>, DirectoryError>;

    /// Admits one more attempt counted under `key` at `now` unless `limit` is reached, and says
    /// whether it was admitted.
    ///
    /// # Errors
    ///
    /// [`DirectoryError`] where the store fails.
    async fn admit(
        &self,
        key: &AttemptKey,
        limit: AttemptLimit,
        now: i64,
    ) -> Result<bool, DirectoryError>;
}

/// The people's store failed the provider; carries why.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DirectoryError(pub String);

impl fmt::Display for DirectoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the people's store failed: {}", self.0)
    }
}

impl std::error::Error for DirectoryError {}
