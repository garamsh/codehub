//! Export: a snapshot of a repository's refs, written as one full bundle to a layout (ADR 0071).

use std::collections::BTreeSet;
use std::fmt;

use crate::domain::source::address::Address;
use crate::domain::source::changeset::{Change, Changeset};
use crate::domain::source::encoding::EncodeError;
use crate::domain::source::file::File;
use crate::domain::tenancy::bundle::{Blob, Entry, EntryKind, Manifest, Metadata, Refs};
use crate::domain::tenancy::name::{OrganisationName, RepositoryName};
use crate::domain::tenancy::repository::RepositoryId;
use crate::port::driven::source::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use crate::port::driven::source::object_store::{ObjectStore, ObjectStoreError};
use crate::port::driven::tenancy::bundle_format::{BundleFormat, BundleFormatError};
use crate::port::driven::tenancy::bundle_store::{BundleFile, BundleStore, BundleStoreError};
use crate::port::driven::tenancy::repository_directory::{DirectoryError, RepositoryDirectory};
use crate::use_case::source::stored_file;

/// What an export reads from and writes with.
pub struct Export<'a> {
    /// Where the repository is looked up.
    pub directory: &'a dyn RepositoryDirectory,
    /// Where its changesets and refs are read.
    pub log: &'a dyn ChangesetLog,
    /// Where its objects are read.
    pub objects: &'a dyn ObjectStore,
    /// The layout written.
    pub store: &'a dyn BundleStore,
    /// How the layout is written.
    pub format: &'a dyn BundleFormat,
    /// The most a layer's entries hold before compression
    /// ([`LAYER_LIMIT`](crate::domain::tenancy::bundle::LAYER_LIMIT) outside tests).
    pub layer_limit: u64,
    /// The version of codehub writing the bundle.
    pub codehub_version: &'a str,
}

impl Export<'_> {
    /// Writes `organisation`/`repository` as it is at `now` to the layout. The refs are read
    /// once, then only immutable changesets and objects, so landing goes on meanwhile. The index
    /// is written last, so the bundle appears whole or not at all.
    ///
    /// # Errors
    ///
    /// [`ExportError::OtherRepository`] where the layout holds bundles of another repository,
    /// and otherwise the failure of a port; an object a changeset names that is missing fails it.
    pub async fn run(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        now: i64,
    ) -> Result<(), ExportError> {
        let id = self
            .directory
            .find_repository(organisation, repository)
            .await?;
        let metadata = Metadata {
            organisation: organisation.as_str().to_owned(),
            repository: repository.as_str().to_owned(),
            repository_id: id,
            refs: Refs {
                main: self.log.read_ref(id, Ref::Main).await?,
                last_green: self.log.read_ref(id, Ref::LastGreen).await?,
            },
            base: None,
            created_at: now,
            codehub_version: self.codehub_version.to_owned(),
        };
        let index = self.store.read(BundleFile::Index).await?;
        if let Some(index) = &index {
            self.refuse_another_repository(index, &metadata).await?;
        }

        let changesets = self.reachable(id, metadata.refs).await?;
        let layers = self.write_layers(id, &changesets).await?;
        let manifest = Manifest {
            metadata: self.write_blob(self.format.metadata(&metadata)?).await?,
            layers,
        };
        let manifest = self.write_blob(self.format.manifest(&manifest)?).await?;
        self.store
            .write(BundleFile::Marker, self.format.marker())
            .await?;
        let index = self.format.add_export(index.as_deref(), manifest, now)?;
        self.store.write(BundleFile::Index, index).await?;
        Ok(())
    }

    /// Refuses a layout whose newest bundle is of a repository other than `metadata`'s, since a
    /// layout holds the bundles of one.
    async fn refuse_another_repository(
        &self,
        index: &[u8],
        metadata: &Metadata,
    ) -> Result<(), ExportError> {
        let Some(newest) = self.format.bundle(index, None)? else {
            return Ok(());
        };
        let manifest = self
            .format
            .read_manifest(&self.read_blob(newest.digest).await?)?;
        let held = self
            .format
            .read_metadata(&self.read_blob(manifest.metadata.digest).await?)?;
        if held.repository_id == metadata.repository_id
            && held.organisation == metadata.organisation
            && held.repository == metadata.repository
        {
            Ok(())
        } else {
            Err(ExportError::OtherRepository {
                organisation: held.organisation,
                repository: held.repository,
            })
        }
    }

    async fn read_blob(&self, digest: Address) -> Result<Vec<u8>, ExportError> {
        self.store
            .read(BundleFile::Blob(digest))
            .await?
            .ok_or_else(|| {
                ExportError::Store(BundleStoreError(format!("the layout lacks blob {digest}")))
            })
    }

    async fn write_blob(&self, bytes: Vec<u8>) -> Result<Blob, ExportError> {
        let blob = Blob::of(&bytes);
        self.store
            .write(BundleFile::Blob(blob.digest), bytes)
            .await?;
        Ok(blob)
    }

    /// The changesets reachable from `refs` through every parent, each after its parents.
    async fn reachable(
        &self,
        repository: RepositoryId,
        refs: Refs,
    ) -> Result<Vec<(Address, Changeset)>, ExportError> {
        enum Step {
            Visit(Address),
            Emit(Address, Changeset),
        }
        let mut pending: Vec<Step> = [refs.main, refs.last_green]
            .into_iter()
            .flatten()
            .map(Step::Visit)
            .collect();
        let mut seen = BTreeSet::new();
        let mut ordered = Vec::new();
        // Depth first with an explicit stack: a history is deeper than a call stack.
        while let Some(step) = pending.pop() {
            match step {
                Step::Visit(id) => {
                    if !seen.insert(id) {
                        continue;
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

    /// Writes the objects `changesets` name, then the changesets, as layers within the limit.
    async fn write_layers(
        &self,
        repository: RepositoryId,
        changesets: &[(Address, Changeset)],
    ) -> Result<Vec<Blob>, ExportError> {
        let files: Vec<File> = changesets
            .iter()
            .flat_map(|(_, changeset)| changeset.changes.values())
            .filter_map(|change| match change {
                Change::File(file) => Some(*file),
                Change::Deletion => None,
            })
            .collect();
        let mut objects = BTreeSet::new();
        for file in files {
            objects.insert(file.content);
            objects.extend(stored_file::chunk_addresses(self.objects, repository, file).await?);
        }

        let mut layers = Layers::default();
        for address in objects {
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
        // An empty repository still gets one layer: an image manifest should not list none.
        if !layers.open.is_empty() || layers.written.is_empty() {
            self.close(&mut layers).await?;
        }
        Ok(layers.written)
    }

    async fn add(&self, layers: &mut Layers, entry: Entry) -> Result<(), ExportError> {
        let size = Blob::of(&entry.bytes).size;
        if !layers.open.is_empty() && layers.size.saturating_add(size) > self.layer_limit {
            self.close(layers).await?;
        }
        layers.size = layers.size.saturating_add(size);
        layers.open.push(entry);
        Ok(())
    }

    async fn close(&self, layers: &mut Layers) -> Result<(), ExportError> {
        let layer = self.format.layer(&layers.open)?;
        layers.open.clear();
        layers.size = 0;
        let blob = self.write_blob(layer).await?;
        layers.written.push(blob);
        Ok(())
    }
}

/// The layers written so far and the one being filled.
#[derive(Default)]
struct Layers {
    written: Vec<Blob>,
    open: Vec<Entry>,
    size: u64,
}

/// Why a repository was not exported.
#[derive(Debug)]
pub enum ExportError {
    /// The layout holds bundles of the repository named here, not the one asked for.
    OtherRepository {
        /// Its organisation.
        organisation: String,
        /// Its name.
        repository: String,
    },
    /// The repository could not be looked up.
    Directory(DirectoryError),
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
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OtherRepository {
                organisation,
                repository,
            } => write!(
                f,
                "the layout holds bundles of {organisation}/{repository}; name another"
            ),
            Self::Directory(error) => write!(f, "{error}"),
            Self::Log(error) => write!(f, "{error}"),
            Self::Objects(error) => write!(f, "{error}"),
            Self::Encode(error) => write!(f, "{error}"),
            Self::Store(error) => write!(f, "{error}"),
            Self::Format(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ExportError {}

impl From<DirectoryError> for ExportError {
    fn from(error: DirectoryError) -> Self {
        Self::Directory(error)
    }
}

impl From<ChangesetLogError> for ExportError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}

impl From<ObjectStoreError> for ExportError {
    fn from(error: ObjectStoreError) -> Self {
        Self::Objects(error)
    }
}

impl From<EncodeError> for ExportError {
    fn from(error: EncodeError) -> Self {
        Self::Encode(error)
    }
}

impl From<BundleStoreError> for ExportError {
    fn from(error: BundleStoreError) -> Self {
        Self::Store(error)
    }
}

impl From<BundleFormatError> for ExportError {
    fn from(error: BundleFormatError) -> Self {
        Self::Format(error)
    }
}
