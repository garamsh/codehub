//! Retention: removes from a layout the bundles older than the retention, then every blob no
//! remaining bundle names (ADR 0071, point 11).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Duration;

use crate::domain::store::address::Address;
use crate::port::driven::organisation::bundle_format::{BundleFormat, BundleFormatError};
use crate::port::driven::organisation::bundle_store::{BundleFile, BundleStore, BundleStoreError};
use crate::use_case::organisation::bundle_writing::Progress;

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
    /// The bundles removed from the index, past the retention or missing their manifest.
    pub removed: usize,
    /// Of those, the bundles whose manifest the layout lacks: no import can restore them.
    pub missing: usize,
    /// The bundles left.
    pub left: usize,
    /// Of those, the bundles whose manifest or metadata does not decode, as a later codehub's
    /// may not: while there is one, no blob is removed from the layout.
    pub unreadable: usize,
    /// Whether the newest bundle was to be kept and none imports: then nothing was removed.
    pub none_importable: bool,
    /// The blobs no bundle names that were written too recently to remove. With no bundle left
    /// either, the layout is gone.
    pub held: usize,
}

/// A bundle of the index, as far as it could be read.
enum Read {
    /// The layout lacks its manifest.
    Missing,
    /// Its manifest, or its metadata, does not decode.
    Unreadable(Vec<Address>),
    /// Its manifest decodes: the blobs it names, when it was made where that is known, from its
    /// metadata or else from the index, and whether it imports: its metadata decodes and the
    /// layout holds every layer it names.
    Readable {
        blobs: Vec<Address>,
        created_at: Option<i64>,
        importable: bool,
    },
}

impl Prune<'_> {
    /// Removes the backups made before `before`, keeping the newest bundle that imports where
    /// `keep_newest`,
    /// then every blob no remaining bundle names that was written more than [`UNNAMED_GRACE`]
    /// before `now`. An operator's export is never removed. The index is written before any blob
    /// is removed, so a reader never meets a bundle missing a blob, and only where it is still
    /// the one read, so that a backup added meanwhile stays; a layout left with no bundle and no
    /// blob loses its index and marker too.
    ///
    /// A bundle imports where its manifest and metadata decode and the layout holds every layer it
    /// names; one that does not is never the newest kept. Where `keep_newest` and no bundle
    /// imports, nothing is removed. A bundle whose manifest the layout lacks cannot be restored: it
    /// leaves the index. One whose metadata the layout lacks is as old as the index says, and is
    /// kept, with its blobs, where the index says nothing. One whose manifest or metadata does not
    /// decode may be a later codehub's: it is kept, and no blob is removed while it is there.
    ///
    /// # Errors
    ///
    /// [`PruneError::OtherInstallation`] where the layout holds another installation's backups,
    /// with nothing written or removed; [`PruneError::Changed`] where the index changed since it
    /// was read; [`PruneError::Stopped`] where the progress says to stop; and otherwise the
    /// store's or the format's, a layout that does not answer among them.
    pub async fn run(
        &self,
        now: i64,
        before: i64,
        keep_newest: bool,
    ) -> Result<Pruned, PruneError> {
        let index = self.store.read(BundleFile::Index).await?;
        let mut kept = BTreeSet::new();
        let mut removed = BTreeSet::new();
        let mut missing = 0_usize;
        let mut unreadable = 0_usize;
        let mut left = 0_usize;
        let mut none_importable = false;
        if let Some(index) = &index {
            let bundles = self.format.bundles(index)?;
            let exports = self.format.exports(index)?;
            let created = self.format.created(index)?;
            let held: BTreeSet<Address> = self
                .store
                .blobs()
                .await?
                .into_iter()
                .map(|blob| blob.digest)
                .collect();
            let mut read = Vec::with_capacity(bundles.len());
            for bundle in &bundles {
                read.push((
                    bundle.digest,
                    self.read(bundle.digest, &created, &held).await?,
                ));
            }
            let newest = read
                .iter()
                .rev()
                .find(|(_, bundle)| {
                    matches!(
                        bundle,
                        Read::Readable {
                            importable: true,
                            ..
                        }
                    )
                })
                .map(|(digest, _)| *digest);
            none_importable = keep_newest && newest.is_none() && !read.is_empty();
            for (digest, bundle) in read {
                match bundle {
                    Read::Missing => {
                        missing = missing.saturating_add(1);
                        if !none_importable {
                            removed.insert(digest);
                        }
                    }
                    Read::Unreadable(blobs) => {
                        unreadable = unreadable.saturating_add(1);
                        kept.extend(blobs);
                    }
                    Read::Readable {
                        blobs, created_at, ..
                    } => {
                        if none_importable
                            || exports.contains(&digest)
                            || created_at.is_none_or(|created_at| created_at >= before)
                            || (keep_newest && Some(digest) == newest)
                        {
                            kept.extend(blobs);
                        } else {
                            removed.insert(digest);
                        }
                    }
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
        // they are old enough that no backup can still be writing them. What a bundle that does
        // not decode names is not known, so then none goes.
        let mut held = 0_usize;
        if unreadable == 0 && !none_importable {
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
        }
        if left == 0 && held == 0 {
            self.step().await?;
            self.store.remove(BundleFile::Index).await?;
            self.store.remove(BundleFile::Marker).await?;
        }
        Ok(Pruned {
            removed: removed.len(),
            missing,
            left,
            unreadable,
            none_importable,
            held,
        })
    }

    /// The bundle whose manifest is `digest`, as far as it can be read, made when `created` says
    /// where its metadata is missing.
    async fn read(
        &self,
        digest: Address,
        created: &BTreeMap<Address, i64>,
        held: &BTreeSet<Address>,
    ) -> Result<Read, PruneError> {
        let Some(bytes) = self.store.read(BundleFile::Blob(digest)).await? else {
            return Ok(Read::Missing);
        };
        let Ok(manifest) = self.format.read_manifest(&bytes) else {
            return Ok(Read::Unreadable(vec![digest]));
        };
        let whole = manifest
            .layers
            .iter()
            .all(|layer| held.contains(&layer.digest));
        let mut blobs = vec![digest, manifest.metadata.digest];
        blobs.extend(manifest.layers.iter().map(|layer| layer.digest));
        let Some(bytes) = self
            .store
            .read(BundleFile::Blob(manifest.metadata.digest))
            .await?
        else {
            return Ok(Read::Readable {
                blobs,
                created_at: created.get(&digest).copied(),
                importable: false,
            });
        };
        let Ok(metadata) = self.format.read_metadata(&bytes) else {
            return Ok(Read::Unreadable(blobs));
        };
        if let Some(other) = &metadata.installation
            && other != self.installation
        {
            return Err(PruneError::OtherInstallation(other.clone()));
        }
        Ok(Read::Readable {
            blobs,
            created_at: Some(metadata.created_at),
            importable: whole,
        })
    }

    async fn step(&self) -> Result<(), PruneError> {
        if self.progress.proceed().await {
            Ok(())
        } else {
            Err(PruneError::Stopped)
        }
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
