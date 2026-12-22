//! The release refs of a repository (ADR 0074), each moved by a compare-and-swap on that ref
//! alone.

use std::fmt;

use crate::domain::source::address::Address;
use crate::domain::source::release::{ReleaseName, ReleaseRef};
use crate::domain::tenancy::repository::RepositoryId;

/// Holds each repository's release refs. It applies no rule about where a ref may point: the
/// caller decides that, and these operations only change what it decided over.
#[async_trait::async_trait]
pub trait ReleaseRefs: Send + Sync {
    /// The release refs of `repository`, in name order.
    ///
    /// # Errors
    ///
    /// [`ReleaseRefsError::Backend`].
    async fn list(&self, repository: RepositoryId) -> Result<Vec<ReleaseRef>, ReleaseRefsError>;

    /// The release ref `name`; `None` where the repository has none of that name.
    ///
    /// # Errors
    ///
    /// [`ReleaseRefsError::Backend`].
    async fn get(
        &self,
        repository: RepositoryId,
        name: &ReleaseName,
    ) -> Result<Option<ReleaseRef>, ReleaseRefsError>;

    /// Adds `created` where the repository has no release ref of its name.
    ///
    /// # Errors
    ///
    /// [`ReleaseRefsError::Moved`] where it has one.
    async fn create(
        &self,
        repository: RepositoryId,
        created: &ReleaseRef,
    ) -> Result<(), ReleaseRefsError>;

    /// Points the ref `expected.name` at `target` where it still has `expected`'s target and
    /// folder. The folder is compared too, so that a ref deleted and created again under another
    /// folder is not moved on a bound that was decided for the old one.
    ///
    /// # Errors
    ///
    /// [`ReleaseRefsError::Moved`] where the ref is not as `expected`.
    async fn advance(
        &self,
        repository: RepositoryId,
        expected: &ReleaseRef,
        target: Address,
    ) -> Result<(), ReleaseRefsError>;

    /// Removes the release ref `name` where it still points at `expected`.
    ///
    /// # Errors
    ///
    /// [`ReleaseRefsError::Moved`] where it points elsewhere or is gone.
    async fn delete(
        &self,
        repository: RepositoryId,
        name: &ReleaseName,
        expected: Address,
    ) -> Result<(), ReleaseRefsError>;
}

/// Why the release refs refused or did not answer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ReleaseRefsError {
    /// A compare-and-swap found the ref otherwise than expected; it was not changed.
    Moved {
        /// Where the ref points; `None` where there is none of that name.
        current: Option<Address>,
    },
    /// The backend failed; carries a description.
    Backend(String),
}

impl fmt::Display for ReleaseRefsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Moved {
                current: Some(current),
            } => write!(f, "the release ref is at {current}"),
            Self::Moved { current: None } => f.write_str("there is no such release ref"),
            Self::Backend(description) => write!(f, "release refs failed: {description}"),
        }
    }
}

impl std::error::Error for ReleaseRefsError {}
