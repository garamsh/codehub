//! The bundle store: the files of one bundle layout at a destination the operator chose
//! (ADR 0071).

use std::fmt;
use std::sync::Arc;

use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;

/// A file of a layout.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum BundleFile {
    /// The file that marks the destination as a layout.
    Marker,
    /// The index naming the bundles the layout holds.
    Index,
    /// A blob, by its digest.
    Blob(Address),
}

/// A blob a layout holds, and when it was last written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StoredBlob {
    /// Its digest.
    pub digest: Address,
    /// When it was last written, in seconds since 1970-01-01T00:00:00Z, as the store tells it.
    pub written: i64,
}

/// Reads and writes the files of one layout.
#[async_trait::async_trait]
pub trait BundleStore: Send + Sync {
    /// The content of `file`; `None` where the layout has no such file.
    ///
    /// # Errors
    ///
    /// The store's [`BundleStoreError`].
    async fn read(&self, file: BundleFile) -> Result<Option<Vec<u8>>, BundleStoreError>;

    /// Writes `file`, replacing it whole: a reader sees the old content or the new one, never a
    /// part of either.
    ///
    /// # Errors
    ///
    /// The store's [`BundleStoreError`].
    async fn write(&self, file: BundleFile, bytes: Vec<u8>) -> Result<(), BundleStoreError>;

    /// Writes `file` only where it still holds `expected`, or is absent where that is `None`;
    /// `false`, writing nothing, where it holds anything else. A store that cannot write on a
    /// condition reads `file` again just before the write and compares, which leaves the moment
    /// between the two open to another writer.
    ///
    /// # Errors
    ///
    /// The store's [`BundleStoreError`].
    async fn replace(
        &self,
        file: BundleFile,
        expected: Option<&[u8]>,
        bytes: Vec<u8>,
    ) -> Result<bool, BundleStoreError>;

    /// The blobs the layout holds, with when each was last written, in no set order.
    ///
    /// # Errors
    ///
    /// The store's [`BundleStoreError`].
    async fn blobs(&self) -> Result<Vec<StoredBlob>, BundleStoreError>;

    /// Removes `file`; removing one the layout does not hold succeeds.
    ///
    /// # Errors
    ///
    /// The store's [`BundleStoreError`].
    async fn remove(&self, file: BundleFile) -> Result<(), BundleStoreError>;
}

/// Where the layouts of the backups are: one per repository, under a destination the operator
/// configures (ADR 0071).
pub trait BundleDestination: Send + Sync {
    /// The layout of `repository`'s backups.
    fn layout(&self, repository: RepositoryId) -> Arc<dyn BundleStore>;
}

/// Why the bundle store did not answer; carries a description.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct BundleStoreError(pub String);

impl fmt::Display for BundleStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bundle store failed: {}", self.0)
    }
}

impl std::error::Error for BundleStoreError {}
