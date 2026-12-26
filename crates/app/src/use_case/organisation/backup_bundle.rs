//! Backup: a snapshot of a repository's refs added to its layout, as an increment onto the newest
//! bundle where it can be (ADR 0071, points 5 and 6).

use std::collections::BTreeSet;
use std::fmt;

use crate::domain::organisation::bundle::{BundleKind, Manifest, Metadata, Refs};
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use crate::port::driven::organisation::bundle_format::{BundleFormat, BundleFormatError};
use crate::port::driven::organisation::bundle_store::{BundleFile, BundleStore, BundleStoreError};
use crate::port::driven::organisation::repository_directory::{
    DirectoryError, RepositoryDirectory,
};
use crate::port::driven::store::object_store::ObjectStore;
use crate::use_case::organisation::bundle_writing::{Progress, WriteError, Writer};

/// How many increments follow a full bundle before the next backup is full again, by default.
pub const INCREMENTS: u32 = 30;

/// What a backup reads from and writes with.
pub struct Backup<'a> {
    /// Where the repository's names are looked up.
    pub directory: &'a dyn RepositoryDirectory,
    /// Where its changesets and refs are read.
    pub log: &'a dyn ChangesetLog,
    /// Where its objects are read.
    pub objects: &'a dyn ObjectStore,
    /// The repository's layout.
    pub store: &'a dyn BundleStore,
    /// How the layout is written.
    pub format: &'a dyn BundleFormat,
    /// The most a layer's entries hold before compression
    /// ([`LAYER_LIMIT`](crate::domain::organisation::bundle::LAYER_LIMIT) outside tests).
    pub layer_limit: u64,
    /// How many increments may follow a full bundle.
    pub increments: u32,
    /// The version of codehub writing the bundle.
    pub codehub_version: &'a str,
    /// The installation backing up, as the backup records it.
    pub installation: &'a str,
    /// Told between steps; it may stop the backup.
    pub progress: &'a dyn Progress,
}

/// What a backup wrote.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BackedUp {
    /// A full bundle.
    Full,
    /// An increment onto the newest bundle.
    Increment,
    /// Nothing: the refs are where the newest bundle has them.
    Unchanged,
}

/// The newest bundle of a layout, as a backup builds on it.
struct Base {
    manifest: Manifest,
    metadata: Metadata,
    /// How many increments precede it since the last full bundle, itself included; the most
    /// there can be where an older bundle of the chain cannot be read.
    increments: u32,
    /// Whether every layer it names is in the layout, so that a backup can build on it.
    whole: bool,
}

impl Backup<'_> {
    fn writer(&self) -> Writer<'_> {
        Writer {
            log: self.log,
            objects: self.objects,
            store: self.store,
            format: self.format,
            layer_limit: self.layer_limit,
            progress: self.progress,
        }
    }

    /// Adds a backup of `repository` as it is at `now` to the layout. The refs are read once,
    /// then only immutable changesets and objects, so landing goes on meanwhile. The index is
    /// written last, so the bundle appears whole or not at all.
    ///
    /// # Errors
    ///
    /// [`BackupError::Gone`] where no repository has this identifier or it is deleted,
    /// [`BackupError::OtherRepository`] where the layout holds another repository's bundles,
    /// [`BackupError::OtherInstallation`] where it holds another installation's, both with nothing
    /// written, [`BackupError::Changed`] where its index changed meanwhile, and otherwise the
    /// failure of a port; an object a changeset names that is missing fails it. A newest bundle
    /// that is missing a blob or whose manifest or metadata does not decode is no base: the backup
    /// is full.
    pub async fn run(&self, repository: RepositoryId, now: i64) -> Result<BackedUp, BackupError> {
        let (organisation, name) = self
            .directory
            .names_of(repository)
            .await?
            .ok_or(BackupError::Gone)?;
        let refs = Refs {
            main: self.log.read_ref(repository, Ref::Main).await?,
            last_green: self.log.read_ref(repository, Ref::LastGreen).await?,
        };
        let writer = self.writer();
        let index = self.store.read(BundleFile::Index).await?;
        if let Some(index) = &index {
            self.same_installation(index).await?;
        }
        let base = match &index {
            Some(index) => self.base(index).await?,
            None => None,
        };
        if let Some(base) = &base
            && base.metadata.repository_id != repository
        {
            return Err(BackupError::OtherRepository(base.metadata.repository_id));
        }
        if base
            .as_ref()
            .is_some_and(|base| base.whole && base.metadata.refs == refs)
        {
            return Ok(BackedUp::Unchanged);
        }

        let onto = match base {
            Some(base) if base.whole && self.extends(repository, &base, refs).await? => Some(base),
            Some(_) | None => None,
        };
        let (layers, from, backed_up) = match onto {
            Some(base) => {
                let excluded: BTreeSet<Address> = writer
                    .reachable(repository, base.metadata.refs, &BTreeSet::new())
                    .await?
                    .into_iter()
                    .map(|(address, _)| address)
                    .collect();
                let added = writer.reachable(repository, refs, &excluded).await?;
                let mut layers = base.manifest.layers;
                layers.extend(writer.write_layers(repository, &added, false).await?);
                (layers, Some(base.metadata.refs), BackedUp::Increment)
            }
            None => {
                let changesets = writer.reachable(repository, refs, &BTreeSet::new()).await?;
                // An empty repository still gets one layer: an image manifest should not list
                // none.
                let layers = writer.write_layers(repository, &changesets, true).await?;
                (layers, None, BackedUp::Full)
            }
        };
        let metadata = Metadata {
            organisation: organisation.as_str().to_owned(),
            repository: name.as_str().to_owned(),
            repository_id: repository,
            refs,
            base: from,
            created_at: now,
            codehub_version: self.codehub_version.to_owned(),
            installation: Some(self.installation.to_owned()),
        };
        let manifest = Manifest {
            metadata: writer.write_blob(self.format.metadata(&metadata)?).await?,
            layers,
        };
        let manifest = writer.write_blob(self.format.manifest(&manifest)?).await?;
        self.store
            .write(BundleFile::Marker, self.format.marker())
            .await?;
        let added = self
            .format
            .add(index.as_deref(), manifest, BundleKind::Backup, now)?;
        writer.step().await?;
        // Written only over the index read, so that what a prune or another backup wrote meanwhile
        // is never lost.
        if !self
            .store
            .replace(BundleFile::Index, index.as_deref(), added)
            .await?
        {
            return Err(BackupError::Changed);
        }
        Ok(backed_up)
    }

    /// Fails with [`BackupError::OtherInstallation`] where any bundle of `index` that records an
    /// installation records another one: an export, which records none, may be the newest above
    /// another installation's backups.
    async fn same_installation(&self, index: &[u8]) -> Result<(), BackupError> {
        for bundle in self.format.bundles(index)? {
            if let Some(Metadata {
                installation: Some(other),
                ..
            }) = self.older_metadata(bundle.digest).await?
                && other != self.installation
            {
                return Err(BackupError::OtherInstallation(other));
            }
        }
        Ok(())
    }

    /// The newest bundle of `index`, with the number of increments since the last full bundle;
    /// `None` where it is missing its manifest or metadata or either does not decode. A store
    /// that does not answer fails it, so that the backup is tried again rather than taken in full.
    async fn base(&self, index: &[u8]) -> Result<Option<Base>, BackupError> {
        let bundles = self.format.bundles(index)?;
        let Some(newest) = bundles.last() else {
            return Ok(None);
        };
        let Some(manifest) = self.intact(newest.digest).await? else {
            return Ok(None);
        };
        let Ok(manifest) = self.format.read_manifest(&manifest) else {
            return Ok(None);
        };
        let Some(metadata) = self.metadata(manifest.metadata.digest).await? else {
            return Ok(None);
        };
        let held: BTreeSet<Address> = self
            .store
            .blobs()
            .await?
            .into_iter()
            .map(|blob| blob.digest)
            .collect();
        let whole = manifest
            .layers
            .iter()
            .all(|layer| held.contains(&layer.digest));
        // The chain is counted back through the index: a bundle pruned from under it is gone, and
        // so is what it would have added to the count.
        let mut increments = 0_u32;
        let mut older = bundles.iter().rev().skip(1);
        let mut increment = metadata.base.is_some();
        while increment {
            increments = increments.saturating_add(1);
            increment = match older.next() {
                Some(older) => match self.older_metadata(older.digest).await? {
                    Some(metadata) => metadata.base.is_some(),
                    None => {
                        increments = u32::MAX;
                        false
                    }
                },
                None => false,
            };
        }
        Ok(Some(Base {
            manifest,
            metadata,
            increments,
            whole,
        }))
    }

    /// The bytes of blob `digest`; `None` where the layout lacks it or it does not have its
    /// digest.
    async fn intact(&self, digest: Address) -> Result<Option<Vec<u8>>, BackupError> {
        Ok(self
            .store
            .read(BundleFile::Blob(digest))
            .await?
            .filter(|bytes| Address::of(bytes) == digest))
    }

    /// The metadata blob `digest` holds; `None` where it is missing or does not decode.
    async fn metadata(&self, digest: Address) -> Result<Option<Metadata>, BackupError> {
        Ok(self
            .intact(digest)
            .await?
            .and_then(|bytes| self.format.read_metadata(&bytes).ok()))
    }

    /// The metadata of the bundle whose manifest is `digest`; `None` where either is missing or
    /// does not decode.
    async fn older_metadata(&self, digest: Address) -> Result<Option<Metadata>, BackupError> {
        let Some(manifest) = self.intact(digest).await? else {
            return Ok(None);
        };
        let Ok(manifest) = self.format.read_manifest(&manifest) else {
            return Ok(None);
        };
        self.metadata(manifest.metadata.digest).await
    }

    /// Whether a backup of `refs` can be an increment onto `base`: the base's `main` is on the
    /// current `main`'s first-parent chain, and fewer increments than the limit precede it.
    async fn extends(
        &self,
        repository: RepositoryId,
        base: &Base,
        refs: Refs,
    ) -> Result<bool, BackupError> {
        if base.increments >= self.increments {
            return Ok(false);
        }
        let Some(from) = base.metadata.refs.main else {
            return Ok(true);
        };
        let mut at = refs.main;
        while let Some(id) = at {
            if id == from {
                return Ok(true);
            }
            // A long history is walked one changeset at a time: the claim is kept meanwhile.
            self.writer().step().await?;
            at = self.log.get(repository, id).await?.parents.first().copied();
        }
        Ok(false)
    }
}

/// Why a backup was not written.
#[derive(Debug)]
pub enum BackupError {
    /// No repository has this identifier, or it is deleted.
    Gone,
    /// The layout holds the bundles of the repository with this identifier.
    OtherRepository(RepositoryId),
    /// The layout holds the backups of the installation with this value.
    OtherInstallation(String),
    /// The layout's index changed since it was read.
    Changed,
    /// The repository's names could not be looked up.
    Directory(DirectoryError),
    /// The layers, or the layout, could not be read or written.
    Write(WriteError),
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Gone => write!(f, "the repository is deleted or does not exist"),
            Self::OtherRepository(id) => {
                write!(f, "the layout holds bundles of repository {}", id.value())
            }
            Self::OtherInstallation(other) => write!(
                f,
                "the layout holds the backups of another installation ({other}); \
                 nothing was written there: back this installation up to a new destination"
            ),
            Self::Changed => write!(f, "the layout's index changed while the backup was written"),
            Self::Directory(error) => write!(f, "{error}"),
            Self::Write(WriteError::Log(error)) => write!(f, "{error}"),
            Self::Write(WriteError::Objects(error)) => write!(f, "{error}"),
            Self::Write(WriteError::Encode(error)) => write!(f, "{error}"),
            Self::Write(WriteError::Store(error)) => write!(f, "{error}"),
            Self::Write(WriteError::Format(error)) => write!(f, "{error}"),
            Self::Write(WriteError::Stopped) => write!(f, "the backup lost its claim"),
        }
    }
}

impl std::error::Error for BackupError {}

impl From<DirectoryError> for BackupError {
    fn from(error: DirectoryError) -> Self {
        Self::Directory(error)
    }
}

impl From<WriteError> for BackupError {
    fn from(error: WriteError) -> Self {
        Self::Write(error)
    }
}

impl From<ChangesetLogError> for BackupError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Write(WriteError::Log(error))
    }
}

impl From<BundleStoreError> for BackupError {
    fn from(error: BundleStoreError) -> Self {
        Self::Write(WriteError::Store(error))
    }
}

impl From<BundleFormatError> for BackupError {
    fn from(error: BundleFormatError) -> Self {
        Self::Write(WriteError::Format(error))
    }
}
