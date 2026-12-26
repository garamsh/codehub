//! Whether the person a grant names is suspended, which the people's store knows.

use std::fmt;

use crate::domain::provider::id::Subject;

/// The suspensions of the people the provider's grants name.
#[async_trait::async_trait]
pub trait Suspensions: Send + Sync {
    /// Whether the person named `subject` is suspended; `false` for a subject no person has.
    ///
    /// # Errors
    ///
    /// [`SuspensionsError`] where the store fails.
    async fn suspended(&self, subject: &Subject) -> Result<bool, SuspensionsError>;
}

/// The store failed to say whether a person is suspended; carries why.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SuspensionsError(pub String);

impl fmt::Display for SuspensionsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the suspensions could not be read: {}", self.0)
    }
}

impl std::error::Error for SuspensionsError {}
