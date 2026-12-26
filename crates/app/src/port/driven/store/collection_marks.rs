//! The collection marks: the objects a sweep found unreferenced and old enough to collect, and
//! which of them a later sweep has claimed for deletion (ADR 0083). Marks and the references
//! that check them are serialised by the store, so a claim and a reference to the same object
//! never both succeed.

use std::collections::BTreeSet;
use std::fmt;

use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;

/// An object's mark.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mark {
    /// The marked object.
    pub address: Address,
    /// When the sweep that found it unreferenced marked it, in seconds since
    /// 1970-01-01T00:00:00Z.
    pub marked_at: i64,
    /// Whether a sweep claimed it, so that the object is being deleted and a reference to it
    /// fails as if it were missing.
    pub claimed: bool,
}

/// The marks of each repository's objects.
#[async_trait::async_trait]
pub trait CollectionMarks: Send + Sync {
    /// Marks those of `addresses` that are not marked yet, at `now`.
    ///
    /// # Errors
    ///
    /// [`CollectionMarksError`] where the store fails.
    async fn mark(
        &self,
        repository: RepositoryId,
        addresses: &[Address],
        now: i64,
    ) -> Result<(), CollectionMarksError>;

    /// Every mark of `repository`'s objects, claimed or not.
    ///
    /// # Errors
    ///
    /// [`CollectionMarksError`] where the store fails.
    async fn marks(&self, repository: RepositoryId) -> Result<Vec<Mark>, CollectionMarksError>;

    /// Claims those of `addresses` whose marks are still unclaimed, and returns them; a mark a
    /// reference removed meanwhile is not claimed.
    ///
    /// # Errors
    ///
    /// [`CollectionMarksError`] where the store fails.
    async fn claim(
        &self,
        repository: RepositoryId,
        addresses: &[Address],
    ) -> Result<Vec<Address>, CollectionMarksError>;

    /// Removes the marks of `addresses`, claimed or not: those whose objects were deleted, and
    /// those a sweep found referenced again.
    ///
    /// # Errors
    ///
    /// [`CollectionMarksError`] where the store fails.
    async fn unmark(
        &self,
        repository: RepositoryId,
        addresses: &[Address],
    ) -> Result<(), CollectionMarksError>;

    /// What a request that references `addresses` checks first, in a transaction of its own:
    /// removes their unclaimed marks, so that no sweep deletes them, and returns those whose marks
    /// are claimed, which the request answers as missing.
    ///
    /// # Errors
    ///
    /// [`CollectionMarksError`] where the store fails.
    async fn keep(
        &self,
        repository: RepositoryId,
        addresses: &[Address],
    ) -> Result<BTreeSet<Address>, CollectionMarksError>;
}

/// The marks of no object: for a graph that never collects, such as a harness that builds the
/// services without the marks.
#[derive(Clone, Copy, Default, Debug)]
pub struct Unmarked;

#[async_trait::async_trait]
impl CollectionMarks for Unmarked {
    async fn mark(
        &self,
        _repository: RepositoryId,
        _addresses: &[Address],
        _now: i64,
    ) -> Result<(), CollectionMarksError> {
        Err(CollectionMarksError(
            "these services were built without collection marks".to_owned(),
        ))
    }

    async fn marks(&self, _repository: RepositoryId) -> Result<Vec<Mark>, CollectionMarksError> {
        Ok(Vec::new())
    }

    async fn claim(
        &self,
        _repository: RepositoryId,
        _addresses: &[Address],
    ) -> Result<Vec<Address>, CollectionMarksError> {
        Ok(Vec::new())
    }

    async fn unmark(
        &self,
        _repository: RepositoryId,
        _addresses: &[Address],
    ) -> Result<(), CollectionMarksError> {
        Ok(())
    }

    async fn keep(
        &self,
        _repository: RepositoryId,
        _addresses: &[Address],
    ) -> Result<BTreeSet<Address>, CollectionMarksError> {
        Ok(BTreeSet::new())
    }
}

/// Why the marks did not answer; carries a description.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CollectionMarksError(pub String);

impl fmt::Display for CollectionMarksError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the collection marks failed: {}", self.0)
    }
}

impl std::error::Error for CollectionMarksError {}
