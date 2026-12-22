//! Retention: removes from a layout the bundles older than the retention, then every blob no
//! remaining bundle names (ADR 0071, point 11).

use std::collections::BTreeSet;
use std::fmt;
use std::time::Duration;

use crate::domain::source::address::Address;
use crate::port::driven::tenancy::bundle_format::{BundleFormat, BundleFormatError};
use crate::port::driven::tenancy::bundle_store::{BundleFile, BundleStore, BundleStoreError};

/// How long a bundle is kept, by default.
pub const RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// What a prune reads and writes.
pub struct Prune<'a> {
    /// The layout pruned.
    pub store: &'a dyn BundleStore,
    /// How it is written.
    pub format: &'a dyn BundleFormat,
}

/// What a prune left.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Pruned {
    /// The bundles removed from the index.
    pub removed: usize,
    /// The bundles left; none means the layout is gone.
    pub left: usize,
}

impl Prune<'_> {
    /// Removes the bundles made before `before`, keeping the newest where `keep_newest`, then
    /// every blob no remaining bundle names. The index is written before any blob is removed, so a
    /// reader never meets a bundle missing a blob; one left with no bundle is removed with the
    /// layout's marker.
    ///
    /// # Errors
    ///
    /// The store's or the format's; a bundle whose manifest or metadata cannot be read fails it,
    /// since its age is not known.
    pub async fn run(&self, before: i64, keep_newest: bool) -> Result<Pruned, PruneError> {
        let Some(index) = self.store.read(BundleFile::Index).await? else {
            return Ok(Pruned {
                removed: 0,
                left: 0,
            });
        };
        let bundles = self.format.bundles(&index)?;
        let newest = bundles.last().map(|newest| newest.digest);
        let mut kept = BTreeSet::new();
        let mut removed = BTreeSet::new();
        for bundle in &bundles {
            let manifest = self
                .format
                .read_manifest(&self.blob(bundle.digest).await?)?;
            let metadata = self
                .format
                .read_metadata(&self.blob(manifest.metadata.digest).await?)?;
            if metadata.created_at >= before || (keep_newest && Some(bundle.digest) == newest) {
                kept.insert(bundle.digest);
                kept.insert(manifest.metadata.digest);
                kept.extend(manifest.layers.iter().map(|layer| layer.digest));
            } else {
                removed.insert(bundle.digest);
            }
        }
        let left = bundles.len().saturating_sub(removed.len());
        if !removed.is_empty() {
            let index = self.format.without(&index, &removed)?;
            self.store.write(BundleFile::Index, index).await?;
        }
        // Blobs a backup wrote and never named, as one stopped before its index, go too.
        for blob in self.store.blobs().await? {
            if !kept.contains(&blob) {
                self.store.remove(BundleFile::Blob(blob)).await?;
            }
        }
        if left == 0 {
            self.store.remove(BundleFile::Index).await?;
            self.store.remove(BundleFile::Marker).await?;
        }
        Ok(Pruned {
            removed: removed.len(),
            left,
        })
    }

    async fn blob(&self, digest: Address) -> Result<Vec<u8>, PruneError> {
        self.store
            .read(BundleFile::Blob(digest))
            .await?
            .ok_or_else(|| {
                PruneError::Store(BundleStoreError(format!("the layout lacks blob {digest}")))
            })
    }
}

/// Why a layout was not pruned.
#[derive(Debug)]
pub enum PruneError {
    /// The layout could not be read or written.
    Store(BundleStoreError),
    /// Its content could not be decoded.
    Format(BundleFormatError),
}

impl fmt::Display for PruneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => write!(f, "{error}"),
            Self::Format(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for PruneError {}

impl From<BundleStoreError> for PruneError {
    fn from(error: BundleStoreError) -> Self {
        Self::Store(error)
    }
}

impl From<BundleFormatError> for PruneError {
    fn from(error: BundleFormatError) -> Self {
        Self::Format(error)
    }
}
