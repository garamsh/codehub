//! What an artifact registry holds under a repository, as the repository's purge removes it
//! (ADR 0097). The port knows no format: which artifacts there are, and how the registry is asked
//! and authorised, are the adapter's.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use crate::domain::organisation::name::{OrganisationName, RepositoryName};

/// How much longer the name purged is known to be the purged repository's, once the claim on it has
/// been renewed; [`Duration::ZERO`] where it could not be.
pub type Holding<'a> = Pin<Box<dyn Future<Output = Duration> + Send + 'a>>;

/// Renews the claim on the name purged, and answers how much longer it is held. A removal asks it
/// right before it is sent, so that a holder whose clocks stood still while it was not running, as
/// in a paused machine, learns that it lost the claim before it removes anything.
pub type NameHeld<'a> = dyn Fn() -> Holding<'a> + Send + Sync + 'a;

/// Removes what a registry holds under a repository.
#[async_trait::async_trait]
pub trait RepositoryImages: Send + Sync {
    /// Removes every image named under the repository `<organisation>/<repository>`. Safe to
    /// repeat: what is already gone is no error, and a repository that holds nothing succeeds.
    ///
    /// Once the name is let go it may be another repository's, so no removal is sent unless
    /// `held`, awaited right before it, still answers more than the longest that removal may take.
    ///
    /// # Errors
    ///
    /// [`RepositoryImagesError::Backend`] where the registry did not remove all of it, and
    /// [`RepositoryImagesError::NotHeld`] where `held` ran short; what was removed stays removed.
    async fn purge_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        held: &NameHeld<'_>,
    ) -> Result<(), RepositoryImagesError>;
}

/// Why a repository's images were not removed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum RepositoryImagesError {
    /// The registry failed; carries a description.
    Backend(String),
    /// The name was not held for long enough to send another removal.
    NotHeld,
}

impl fmt::Display for RepositoryImagesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(description) => write!(f, "the image registry failed: {description}"),
            Self::NotHeld => f.write_str("the name is not held for long enough to remove an image"),
        }
    }
}

impl std::error::Error for RepositoryImagesError {}
