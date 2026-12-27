//! The commits of a repository as the store takes them: a commit, its folders, its root and its
//! skip list entry, written in one transaction and held from collection while the ledger moves a
//! ref to it (ADR 0113 "Writing"). The word is ADR 0112's; until a repository's source is Git
//! objects (#497), a commit is a changeset and a folder a tree.

use std::collections::BTreeMap;
use std::fmt;

use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::ancestry::Skip;
use crate::domain::store::tree::Tree;
use crate::port::driven::store::object_store::ObjectStoreError;

/// How long a write is held, in seconds: a ref is not moved to a commit whose write is older.
pub const HOLD: i64 = 60 * 60;

/// A commit to write, and everything written with it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct NewCommit {
    /// The commit's encoding, whose address is its identifier.
    pub encoding: Vec<u8>,
    /// The address of its root folder.
    pub root: Address,
    /// The folders its derivation wrote, by address.
    pub folders: BTreeMap<Address, Tree>,
    /// Its skip list entry.
    pub skip: Skip,
    /// The objects of the files it adds: their contents, and the chunks of the chunked ones.
    pub adds: Vec<Address>,
}

impl NewCommit {
    /// The commit's identifier.
    #[must_use]
    pub fn id(&self) -> Address {
        Address::of(&self.encoding)
    }
}

/// Writes commits.
#[async_trait::async_trait]
pub trait Commits: Send + Sync {
    /// Writes `commit` and all it carries, in one transaction, and removes the unclaimed
    /// collection marks of the objects it adds. Returns when the hold ends: [`HOLD`] after the
    /// write, in seconds since 1970-01-01T00:00:00Z by the store's clock. What is already written
    /// stays as it is, so writing a commit again changes nothing but the hold.
    ///
    /// # Errors
    ///
    /// [`CommitsError::Missing`] where a sweep has claimed an object the commit adds, and
    /// [`CommitsError::Backend`] where the store fails. Nothing is written on the first.
    async fn write(
        &self,
        repository: RepositoryId,
        commit: &NewCommit,
    ) -> Result<i64, CommitsError>;
}

/// Why a commit was not written.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum CommitsError {
    /// An object the commit adds is being removed by collection.
    Missing(Address),
    /// The store's backend failed; carries a description.
    Backend(String),
}

impl fmt::Display for CommitsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(address) => write!(f, "object {address} is not stored"),
            Self::Backend(description) => write!(f, "writing a commit failed: {description}"),
        }
    }
}

impl std::error::Error for CommitsError {}

impl From<CommitsError> for ObjectStoreError {
    fn from(error: CommitsError) -> Self {
        match error {
            CommitsError::Missing(address) => Self::NotFound(address),
            CommitsError::Backend(_) => Self::Backend(error.to_string()),
        }
    }
}
