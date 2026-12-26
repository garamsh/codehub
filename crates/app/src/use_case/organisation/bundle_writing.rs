//! What an export and a backup share: the walk of a repository's changesets from its refs, and
//! the writing of their objects and encodings as a bundle's layers (ADR 0071).

use std::collections::BTreeSet;

use crate::domain::ledger::changeset::{Change, Changeset};
use crate::domain::organisation::bundle::{Blob, Entry, EntryKind, Refs};
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::encoding::EncodeError;
use crate::domain::store::file::File;
use crate::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError};
use crate::port::driven::organisation::bundle_format::{BundleFormat, BundleFormatError};
use crate::port::driven::organisation::bundle_store::{BundleFile, BundleStore, BundleStoreError};
use crate::port::driven::store::object_store::{ObjectStore, ObjectStoreError};
use crate::use_case::store::stored_file;

/// What a long write tells between its steps; it may stop the write.
#[async_trait::async_trait]
pub trait Progress: Send + Sync {
    /// Called between bounded steps; `false` stops the write, which then fails with
    /// [`WriteError::Stopped`].
    async fn proceed(&self) -> bool;

    /// Called just before a step that cannot be undone, such as a deletion; unlike
    /// [`Progress::proceed`], which may answer from a recent check, it checks anew. `false` stops
    /// the work before that step.
    async fn confirm(&self) -> bool {
        self.proceed().await
    }
}

/// A write that is never stopped.
pub struct Unstopped;

#[async_trait::async_trait]
impl Progress for Unstopped {
    async fn proceed(&self) -> bool {
        true
    }
}

/// How many changesets a walk visits between two calls of [`Progress::proceed`].
const VISITS_PER_STEP: usize = 1000;

/// Why a bundle's layers were not written.
#[derive(Debug)]
pub enum WriteError {
    /// The changeset log failed.
    Log(ChangesetLogError),
    /// An object could not be read.
    Objects(ObjectStoreError),
    /// A changeset has no encoding.
    Encode(EncodeError),
    /// The layout could not be read or written.
    Store(BundleStoreError),
    /// The bundle could not be encoded, or the layout's content not decoded.
    Format(BundleFormatError),
    /// [`Progress::proceed`] stopped the write.
    Stopped,
}

impl From<ChangesetLogError> for WriteError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}

impl From<ObjectStoreError> for WriteError {
    fn from(error: ObjectStoreError) -> Self {
        Self::Objects(error)
    }
}

impl From<EncodeError> for WriteError {
    fn from(error: EncodeError) -> Self {
        Self::Encode(error)
    }
}

impl From<BundleStoreError> for WriteError {
    fn from(error: BundleStoreError) -> Self {
        Self::Store(error)
    }
}

impl From<BundleFormatError> for WriteError {
    fn from(error: BundleFormatError) -> Self {
        Self::Format(error)
    }
}

/// Reads a repository and writes to one layout.
pub struct Writer<'a> {
    /// Where the changesets are read.
    pub log: &'a dyn ChangesetLog,
    /// Where the objects are read.
    pub objects: &'a dyn ObjectStore,
    /// The layout written.
    pub store: &'a dyn BundleStore,
    /// How the layout is written.
    pub format: &'a dyn BundleFormat,
    /// The most a layer's entries hold before compression.
    pub layer_limit: u64,
    /// Told between steps.
    pub progress: &'a dyn Progress,
}

impl Writer<'_> {
    /// Tells the progress of a step.
    ///
    /// # Errors
    ///
    /// [`WriteError::Stopped`] where it says to stop.
    pub async fn step(&self) -> Result<(), WriteError> {
        if self.progress.proceed().await {
            Ok(())
        } else {
            Err(WriteError::Stopped)
        }
    }

    /// The bytes of the blob `digest`, checked against it.
    ///
    /// # Errors
    ///
    /// [`WriteError::Store`] where the layout lacks the blob or its bytes do not have its digest.
    pub async fn read_blob(&self, digest: Address) -> Result<Vec<u8>, WriteError> {
        let bytes = self
            .store
            .read(BundleFile::Blob(digest))
            .await?
            .ok_or_else(|| BundleStoreError(format!("the layout lacks blob {digest}")))?;
        if Address::of(&bytes) == digest {
            Ok(bytes)
        } else {
            Err(WriteError::Store(BundleStoreError(format!(
                "blob {digest} does not have its digest"
            ))))
        }
    }

    /// Writes `bytes` as a blob and describes it.
    ///
    /// # Errors
    ///
    /// The store's.
    pub async fn write_blob(&self, bytes: Vec<u8>) -> Result<Blob, WriteError> {
        let blob = Blob::of(&bytes);
        self.store
            .write(BundleFile::Blob(blob.digest), bytes)
            .await?;
        Ok(blob)
    }

    /// The changesets reachable from `refs` through every parent and not from any of
    /// `excluded`, each after its parents.
    ///
    /// # Errors
    ///
    /// The log's, and [`WriteError::Stopped`].
    pub async fn reachable(
        &self,
        repository: RepositoryId,
        refs: Refs,
        excluded: &BTreeSet<Address>,
    ) -> Result<Vec<(Address, Changeset)>, WriteError> {
        enum Step {
            Visit(Address),
            Emit(Address, Changeset),
        }
        let mut pending: Vec<Step> = [refs.main, refs.last_green]
            .into_iter()
            .flatten()
            .map(Step::Visit)
            .collect();
        let mut seen = excluded.clone();
        let mut ordered = Vec::new();
        let mut visits = 0_usize;
        // Depth first with an explicit stack: a history is deeper than a call stack.
        while let Some(step) = pending.pop() {
            match step {
                Step::Visit(id) => {
                    if !seen.insert(id) {
                        continue;
                    }
                    visits = visits.saturating_add(1);
                    if visits.is_multiple_of(VISITS_PER_STEP) {
                        self.step().await?;
                    }
                    let changeset = self.log.get(repository, id).await?;
                    let parents = changeset.parents.clone();
                    pending.push(Step::Emit(id, changeset));
                    pending.extend(parents.into_iter().map(Step::Visit));
                }
                Step::Emit(id, changeset) => ordered.push((id, changeset)),
            }
        }
        Ok(ordered)
    }

    /// Writes the objects `changesets` name, then the changesets, as layers within the limit. An
    /// empty list of changesets gives one empty layer where `at_least_one`, and none otherwise.
    ///
    /// # Errors
    ///
    /// The ports', an object a changeset names that is missing included, and
    /// [`WriteError::Stopped`].
    pub async fn write_layers(
        &self,
        repository: RepositoryId,
        changesets: &[(Address, Changeset)],
        at_least_one: bool,
    ) -> Result<Vec<Blob>, WriteError> {
        let files: Vec<File> = changesets
            .iter()
            .flat_map(|(_, changeset)| changeset.changes.values())
            .filter_map(|change| match change {
                Change::File(file) => Some(*file),
                Change::Deletion => None,
            })
            .collect();
        // Each read may be slow, and many come before the first layer closes: the progress is told
        // before each, so that a long gathering keeps its claim.
        let mut objects = BTreeSet::new();
        for file in files {
            self.step().await?;
            objects.insert(file.content);
            objects.extend(stored_file::chunk_addresses(self.objects, repository, file).await?);
        }

        let mut layers = Layers::default();
        for address in objects {
            self.step().await?;
            let entry = Entry {
                kind: EntryKind::Object,
                address,
                bytes: self.objects.get(repository, address).await?,
            };
            self.add(&mut layers, entry).await?;
        }
        for (address, changeset) in changesets {
            let entry = Entry {
                kind: EntryKind::Changeset,
                address: *address,
                bytes: changeset.encode()?,
            };
            self.add(&mut layers, entry).await?;
        }
        if !layers.open.is_empty() || (at_least_one && layers.written.is_empty()) {
            self.close(&mut layers).await?;
        }
        Ok(layers.written)
    }

    async fn add(&self, layers: &mut Layers, entry: Entry) -> Result<(), WriteError> {
        let size = Blob::of(&entry.bytes).size;
        if !layers.open.is_empty() && layers.size.saturating_add(size) > self.layer_limit {
            self.close(layers).await?;
        }
        layers.size = layers.size.saturating_add(size);
        layers.open.push(entry);
        Ok(())
    }

    async fn close(&self, layers: &mut Layers) -> Result<(), WriteError> {
        let layer = self.format.layer(&layers.open)?;
        layers.open.clear();
        layers.size = 0;
        let blob = self.write_blob(layer).await?;
        layers.written.push(blob);
        self.step().await
    }
}

/// The layers written so far and the one being filled.
#[derive(Default)]
struct Layers {
    written: Vec<Blob>,
    open: Vec<Entry>,
    size: u64,
}
