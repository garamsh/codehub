//! Import: a new repository made from one bundle of a layout, hidden until it is complete
//! (ADR 0071).

use std::collections::BTreeSet;
use std::fmt;

use crate::domain::ledger::changeset::{Change, Changeset};
use crate::domain::organisation::bundle::{Blob, Entry, EntryKind, Manifest, Metadata};
use crate::domain::organisation::name::{OrganisationName, RepositoryName};
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::encoding::DecodeError;
use crate::port::driven::index::derived_data::{DerivedData, DerivedDataError};
use crate::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use crate::port::driven::organisation::bundle_format::{BundleFormat, BundleFormatError};
use crate::port::driven::organisation::bundle_store::{BundleFile, BundleStore, BundleStoreError};
use crate::port::driven::organisation::repository_directory::{
    DirectoryError, RepositoryDirectory,
};
use crate::port::driven::store::object_store::{ObjectStore, ObjectStoreError};
use crate::port::driving::workspaces::source_control::LandError;
use crate::use_case::index::ancestry;
use crate::use_case::ledger::land::derive_trees;
use crate::use_case::store::stored_file;

/// What an import reads from and writes to.
pub struct Import<'a> {
    /// Where the repository is created and revealed.
    pub directory: &'a dyn RepositoryDirectory,
    /// Where its changesets and refs are written.
    pub log: &'a dyn ChangesetLog,
    /// Where its trees are written.
    pub derived: &'a dyn DerivedData,
    /// Where its objects are written.
    pub objects: &'a dyn ObjectStore,
    /// The layout read.
    pub store: &'a dyn BundleStore,
    /// How the layout is read.
    pub format: &'a dyn BundleFormat,
}

impl Import<'_> {
    /// Creates `organisation`/`repository` from the bundle named `bundle`, or the newest, and
    /// returns its new identifier.
    ///
    /// Every blob is checked against its digest and every entry against its name. The repository
    /// is hidden while its objects and changesets are written, their trees derived and its refs
    /// set, and is then made visible in one step. A failure after it was created leaves it
    /// hidden, holding its name.
    ///
    /// # Errors
    ///
    /// The [`ImportError`] naming why. [`ImportError::Directory`] with
    /// [`DirectoryError::RepositoryExists`] where the name is taken.
    pub async fn run(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        bundle: Option<&str>,
    ) -> Result<RepositoryId, ImportError> {
        // The manifest and metadata are read first, so that a bundle refused by them creates
        // nothing.
        let (manifest, metadata) = self.open(bundle).await?;
        let id = self
            .directory
            .create_hidden_repository(organisation, repository)
            .await?;

        let mut written = Written::default();
        for layer in &manifest.layers {
            self.directory.record_import_progress(id).await?;
            let bytes = self.blob(*layer).await?;
            for entry in self.format.entries(&bytes)? {
                self.apply(id, entry, &mut written).await?;
            }
        }

        for (name, target) in [
            (Ref::Main, metadata.refs.main),
            (Ref::LastGreen, metadata.refs.last_green),
        ] {
            let Some(target) = target else { continue };
            if !written.changesets.contains(&target) {
                return Err(ImportError::Incomplete(target));
            }
            self.log.compare_and_swap(id, name, None, target).await?;
        }
        self.directory.reveal_repository(id).await?;
        Ok(id)
    }

    async fn open(&self, bundle: Option<&str>) -> Result<(Manifest, Metadata), ImportError> {
        let index = self
            .store
            .read(BundleFile::Index)
            .await?
            .ok_or(ImportError::NoBundle)?;
        let found = self
            .format
            .bundle(&index, bundle)?
            .ok_or(ImportError::NoBundle)?;
        let manifest = self.format.read_manifest(&self.blob(found).await?)?;
        let metadata = self
            .format
            .read_metadata(&self.blob(manifest.metadata).await?)?;
        Ok((manifest, metadata))
    }

    /// The bytes of `blob`, checked against its digest and size.
    async fn blob(&self, blob: Blob) -> Result<Vec<u8>, ImportError> {
        let bytes = self
            .store
            .read(BundleFile::Blob(blob.digest))
            .await?
            .ok_or(ImportError::Corrupt(blob.digest))?;
        if Blob::of(&bytes) != blob {
            return Err(ImportError::Corrupt(blob.digest));
        }
        Ok(bytes)
    }

    async fn apply(
        &self,
        repository: RepositoryId,
        entry: Entry,
        written: &mut Written,
    ) -> Result<(), ImportError> {
        if !entry.is_intact() {
            return Err(ImportError::Corrupt(entry.address));
        }
        match entry.kind {
            // An increment may name again an object an earlier layer holds.
            EntryKind::Object => {
                if written.objects.insert(entry.address) {
                    self.objects.put(repository, entry.bytes).await?;
                }
            }
            EntryKind::Changeset => {
                if written.changesets.contains(&entry.address) {
                    return Ok(());
                }
                let changeset = Changeset::decode(&entry.bytes)?;
                written.require(&changeset)?;
                self.require_chunks(repository, &changeset, written).await?;
                let trees = derive_trees(self.derived, repository, &changeset).await?;
                self.derived
                    .put_trees(repository, entry.address, trees.value, trees.objects)
                    .await?;
                let parent = changeset.parents.first().copied();
                self.log.append(repository, changeset).await?;
                ancestry::record::<ImportError>(
                    self.log,
                    self.derived,
                    repository,
                    entry.address,
                    parent,
                )
                .await?;
                written.changesets.insert(entry.address);
            }
        }
        Ok(())
    }

    /// Refuses a changeset whose chunked file has a chunk not written before it.
    async fn require_chunks(
        &self,
        repository: RepositoryId,
        changeset: &Changeset,
        written: &Written,
    ) -> Result<(), ImportError> {
        for change in changeset.changes.values() {
            let Change::File(file) = change else { continue };
            let chunks = stored_file::chunk_addresses(self.objects, repository, *file).await?;
            if let Some(missing) = chunks.iter().find(|chunk| !written.objects.contains(chunk)) {
                return Err(ImportError::Incomplete(*missing));
            }
        }
        Ok(())
    }
}

/// What the import has written so far.
#[derive(Default)]
struct Written {
    objects: BTreeSet<Address>,
    changesets: BTreeSet<Address>,
}

impl Written {
    /// Refuses a changeset whose parent or whose file's object has not been written before it.
    fn require(&self, changeset: &Changeset) -> Result<(), ImportError> {
        let parents = changeset
            .parents
            .iter()
            .filter(|parent| !self.changesets.contains(parent));
        let objects = changeset
            .changes
            .values()
            .filter_map(|change| match change {
                Change::File(file) => Some(&file.content),
                Change::Deletion => None,
            })
            .filter(|object| !self.objects.contains(object));
        match parents.chain(objects).next() {
            Some(missing) => Err(ImportError::Incomplete(*missing)),
            None => Ok(()),
        }
    }
}

/// Why a bundle was not imported.
#[derive(Debug)]
pub enum ImportError {
    /// The layout holds no bundle, or none of the name asked for.
    NoBundle,
    /// A blob or entry is missing or does not have the bytes its digest or name says.
    Corrupt(Address),
    /// The bundle names a changeset or object it does not hold before what needs it.
    Incomplete(Address),
    /// An entry is not a changeset's encoding.
    Decode(DecodeError),
    /// The repository could not be created or revealed.
    Directory(DirectoryError),
    /// An object could not be written.
    Objects(ObjectStoreError),
    /// A changeset's trees could not be derived.
    Derive(LandError),
    /// Derived data could not be written.
    Derived(DerivedDataError),
    /// The changeset log failed.
    Log(ChangesetLogError),
    /// The layout could not be read.
    Store(BundleStoreError),
    /// The layout's content could not be decoded.
    Format(BundleFormatError),
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoBundle => f.write_str("the layout holds no such bundle"),
            Self::Corrupt(address) => write!(
                f,
                "the bundle is corrupt: {address} is missing or does not match its bytes"
            ),
            Self::Incomplete(address) => {
                write!(f, "the bundle is incomplete: it lacks {address}")
            }
            Self::Decode(error) => write!(f, "{error}"),
            Self::Directory(error) => write!(f, "{error}"),
            Self::Objects(error) => write!(f, "{error}"),
            Self::Derive(error) => write!(f, "{error}"),
            Self::Derived(error) => write!(f, "{error}"),
            Self::Log(error) => write!(f, "{error}"),
            Self::Store(error) => write!(f, "{error}"),
            Self::Format(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ImportError {}

impl From<DecodeError> for ImportError {
    fn from(error: DecodeError) -> Self {
        Self::Decode(error)
    }
}

impl From<DirectoryError> for ImportError {
    fn from(error: DirectoryError) -> Self {
        Self::Directory(error)
    }
}

impl From<ObjectStoreError> for ImportError {
    fn from(error: ObjectStoreError) -> Self {
        Self::Objects(error)
    }
}

impl From<LandError> for ImportError {
    fn from(error: LandError) -> Self {
        Self::Derive(error)
    }
}

impl From<DerivedDataError> for ImportError {
    fn from(error: DerivedDataError) -> Self {
        Self::Derived(error)
    }
}

impl From<ChangesetLogError> for ImportError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}

impl From<BundleStoreError> for ImportError {
    fn from(error: BundleStoreError) -> Self {
        Self::Store(error)
    }
}

impl From<BundleFormatError> for ImportError {
    fn from(error: BundleFormatError) -> Self {
        Self::Format(error)
    }
}
