//! Retention: removes from a layout the bundles older than the retention, then every blob no
//! remaining bundle names (ADR 0071, point 11).

use std::collections::BTreeSet;
use std::fmt;
use std::time::Duration;

use crate::domain::source::address::Address;
use crate::port::driven::tenancy::bundle_format::{BundleFormat, BundleFormatError};
use crate::port::driven::tenancy::bundle_store::{BundleFile, BundleStore, BundleStoreError};
use crate::use_case::tenancy::bundle_writing::Progress;

/// How long a bundle is kept, by default.
pub const RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// How long a blob no bundle names is left before it is removed, in seconds: a backup writes its
/// blobs before the index names them, and one that is still writing must not lose them to a prune
/// that has lost its claim without knowing it.
pub const UNNAMED_GRACE: i64 = 24 * 60 * 60;

/// What a prune reads and writes.
pub struct Prune<'a> {
    /// The layout pruned.
    pub store: &'a dyn BundleStore,
    /// How it is written.
    pub format: &'a dyn BundleFormat,
    /// The installation pruning: a layout holding another's backups is left as it is.
    pub installation: &'a str,
    /// Told before each write and each removal; it may stop the prune.
    pub progress: &'a dyn Progress,
}

/// What a prune left.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Pruned {
    /// The bundles removed from the index.
    pub removed: usize,
    /// The bundles left.
    pub left: usize,
    /// The blobs no bundle names that were written too recently to remove. With no bundle left
    /// either, the layout is gone.
    pub held: usize,
}

impl Prune<'_> {
    /// Removes the backups made before `before`, keeping the newest bundle where `keep_newest`,
    /// then every blob no remaining bundle names that was written more than [`UNNAMED_GRACE`]
    /// before `now`. An operator's export is never removed. The index is written before any blob
    /// is removed, so a reader never meets a bundle missing a blob, and only where it is still
    /// the one read, so that a backup added meanwhile stays; a layout left with no bundle and no
    /// blob loses its index and marker too.
    ///
    /// # Errors
    ///
    /// [`PruneError::OtherInstallation`] where the layout holds another installation's backups,
    /// with nothing written or removed; [`PruneError::Changed`] where the index changed since it
    /// was read; [`PruneError::Stopped`] where the progress says to stop; and otherwise the
    /// store's or the format's. A bundle whose manifest or metadata cannot be read fails it,
    /// since its age is not known.
    pub async fn run(
        &self,
        now: i64,
        before: i64,
        keep_newest: bool,
    ) -> Result<Pruned, PruneError> {
        let index = self.store.read(BundleFile::Index).await?;
        let mut kept = BTreeSet::new();
        let mut removed = BTreeSet::new();
        let mut left = 0_usize;
        if let Some(index) = &index {
            let bundles = self.format.bundles(index)?;
            let exports = self.format.exports(index)?;
            let newest = bundles.last().map(|newest| newest.digest);
            for bundle in &bundles {
                let manifest = self
                    .format
                    .read_manifest(&self.blob(bundle.digest).await?)?;
                let metadata = self
                    .format
                    .read_metadata(&self.blob(manifest.metadata.digest).await?)?;
                if let Some(other) = &metadata.installation
                    && other != self.installation
                {
                    return Err(PruneError::OtherInstallation(other.clone()));
                }
                if exports.contains(&bundle.digest)
                    || metadata.created_at >= before
                    || (keep_newest && Some(bundle.digest) == newest)
                {
                    kept.insert(bundle.digest);
                    kept.insert(manifest.metadata.digest);
                    kept.extend(manifest.layers.iter().map(|layer| layer.digest));
                } else {
                    removed.insert(bundle.digest);
                }
            }
            left = bundles.len().saturating_sub(removed.len());
            if !removed.is_empty() {
                let rewritten = self.format.without(index, &removed)?;
                self.step().await?;
                if !self
                    .store
                    .replace(BundleFile::Index, Some(index), rewritten)
                    .await?
                {
                    return Err(PruneError::Changed);
                }
            }
        }
        // Blobs a backup wrote and never named, as one stopped before its index, go too, once
        // they are old enough that no backup can still be writing them.
        let mut held = 0_usize;
        for blob in self.store.blobs().await? {
            if kept.contains(&blob.digest) {
                continue;
            }
            if blob.written > now.saturating_sub(UNNAMED_GRACE) {
                held = held.saturating_add(1);
                continue;
            }
            self.step().await?;
            self.store.remove(BundleFile::Blob(blob.digest)).await?;
        }
        if left == 0 && held == 0 {
            self.step().await?;
            self.store.remove(BundleFile::Index).await?;
            self.store.remove(BundleFile::Marker).await?;
        }
        Ok(Pruned {
            removed: removed.len(),
            left,
            held,
        })
    }

    async fn step(&self) -> Result<(), PruneError> {
        if self.progress.proceed().await {
            Ok(())
        } else {
            Err(PruneError::Stopped)
        }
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
    /// The layout holds the backups of the installation with this value.
    OtherInstallation(String),
    /// The index changed since it was read, as a backup added meanwhile changes it.
    Changed,
    /// The progress said to stop, as it does once the claim on the layout is lost.
    Stopped,
    /// The layout could not be read or written.
    Store(BundleStoreError),
    /// Its content could not be decoded.
    Format(BundleFormatError),
}

impl fmt::Display for PruneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OtherInstallation(other) => write!(
                f,
                "the layout holds the backups of another installation ({other}); \
                 nothing was written or removed there"
            ),
            Self::Changed => write!(f, "the layout's index changed while it was pruned"),
            Self::Stopped => write!(f, "the prune lost its claim"),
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
