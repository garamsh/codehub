//! What tells an installation that its object store is its own (issue #468): the installation as
//! its database records it, and the mark it leaves in the store.
//!
//! Objects are keyed by repository id, which two databases number alike, and which a database
//! restored to an earlier point hands out again. So before anything deletes from the store by
//! repository id, the installation compares its database with the mark: the mark names the
//! installation and the highest repository id it had issued when the mark was last raised.

use std::fmt;

/// The installation as its database records it.
#[async_trait::async_trait]
pub trait Installation: Send + Sync {
    /// The value this installation keeps for itself, unique to it, made with its database.
    ///
    /// # Errors
    ///
    /// [`OwnershipError`] where the database did not answer.
    async fn id(&self) -> Result<String, OwnershipError>;

    /// The highest repository id the database has issued, whether that repository is still held
    /// or not; 0 where it has issued none.
    ///
    /// # Errors
    ///
    /// [`OwnershipError`] where the database did not answer.
    async fn highest_repository(&self) -> Result<u64, OwnershipError>;
}

/// The mark in the object store.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct StoreMark {
    /// The installation whose store it is.
    pub installation: String,
    /// The highest repository id that installation had issued when the mark was last raised.
    pub highest_repository: u64,
}

/// Tells one written mark from the next, as the store tags it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct MarkVersion(pub String);

/// What the store holds where the mark goes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Marked {
    /// No mark.
    Absent,
    /// Something that is not a mark; carries why.
    Unreadable(String),
    /// The mark, and the version of it read.
    Present(StoreMark, MarkVersion),
}

/// Reads and writes the mark, each write conditional on what it replaces.
#[async_trait::async_trait]
pub trait StoreMarker: Send + Sync {
    /// What the store holds where the mark goes.
    ///
    /// # Errors
    ///
    /// [`OwnershipError`] where the store did not answer.
    async fn read(&self) -> Result<Marked, OwnershipError>;

    /// Writes `mark` where there is none, and answers whether it did: `false` where a mark, or
    /// anything else, was already there.
    ///
    /// # Errors
    ///
    /// [`OwnershipError`] where the store did not answer.
    async fn create(&self, mark: &StoreMark) -> Result<bool, OwnershipError>;

    /// Writes `mark` over the one read at `version`, and answers whether it did: `false` where the
    /// mark was written again since.
    ///
    /// # Errors
    ///
    /// [`OwnershipError`] where the store did not answer.
    async fn replace(
        &self,
        mark: &StoreMark,
        version: &MarkVersion,
    ) -> Result<bool, OwnershipError>;

    /// Whether the store holds anything besides the mark, in any of its namespaces.
    ///
    /// # Errors
    ///
    /// [`OwnershipError`] where the store did not answer.
    async fn holds_objects(&self) -> Result<bool, OwnershipError>;
}

/// Why the database or the store did not answer; carries a description.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct OwnershipError(pub String);

impl fmt::Display for OwnershipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for OwnershipError {}
