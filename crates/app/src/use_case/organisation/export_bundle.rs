//! Export: a snapshot of a repository's refs, written as one full bundle to a layout (ADR 0071).

use std::collections::BTreeSet;
use std::fmt;

use crate::domain::organisation::bundle::{Blob, BundleKind, Manifest, Metadata, Refs};
use crate::domain::organisation::name::{OrganisationName, RepositoryName};
use crate::domain::store::encoding::EncodeError;
use crate::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use crate::port::driven::organisation::bundle_format::{BundleFormat, BundleFormatError};
use crate::port::driven::organisation::bundle_store::{BundleFile, BundleStore, BundleStoreError};
use crate::port::driven::organisation::repository_directory::{
    DirectoryError, RepositoryDirectory,
};
use crate::port::driven::store::object_store::{ObjectStore, ObjectStoreError};
use crate::use_case::organisation::bundle_writing::{Unstopped, WriteError, Writer};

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
    /// ([`LAYER_LIMIT`](crate::domain::organisation::bundle::LAYER_LIMIT) outside tests).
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
    /// [`ExportError::Changed`] where its index changed meanwhile,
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
            installation: None,
        };
        let writer = Writer {
            log: self.log,
            objects: self.objects,
            store: self.store,
            format: self.format,
            layer_limit: self.layer_limit,
            progress: &Unstopped,
        };
        let index = self.store.read(BundleFile::Index).await?;
        if let Some(index) = &index {
            self.refuse_another_repository(&writer, index, &metadata)
                .await?;
        }

        let changesets = writer
            .reachable(id, metadata.refs, &BTreeSet::new())
            .await?;
        // An empty repository still gets one layer: an image manifest should not list none.
        let layers = writer.write_layers(id, &changesets, true).await?;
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
            .add(index.as_deref(), manifest, BundleKind::Export, now)?;
        // Written only over the index read, so that what a worker's backup or prune wrote
        // meanwhile is never lost.
        if !self
            .store
            .replace(BundleFile::Index, index.as_deref(), added)
            .await?
        {
            return Err(ExportError::Changed);
        }
        Ok(())
    }

    /// Refuses a layout whose newest bundle is of a repository other than `metadata`'s, since a
    /// layout holds the bundles of one.
    async fn refuse_another_repository(
        &self,
        writer: &Writer<'_>,
        index: &[u8],
        metadata: &Metadata,
    ) -> Result<(), ExportError> {
        let Some(newest) = self.format.bundle(index, None)? else {
            return Ok(());
        };
        let held = held_metadata(writer, newest).await?;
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
}

/// The metadata of the bundle whose manifest is `manifest`, its blobs checked against their
/// digests.
///
/// # Errors
///
/// The layout's or the format's.
pub(crate) async fn held_metadata(
    writer: &Writer<'_>,
    manifest: Blob,
) -> Result<Metadata, WriteError> {
    let manifest = writer
        .format
        .read_manifest(&writer.read_blob(manifest.digest).await?)?;
    Ok(writer
        .format
        .read_metadata(&writer.read_blob(manifest.metadata.digest).await?)?)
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
    /// The layout's index changed while the export was written, as a worker's backup or prune
    /// changes it: nothing was added to the index, and the export can be run again.
    Changed,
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
            Self::Changed => write!(
                f,
                "the layout's index changed while the export was written; run it again"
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

impl From<WriteError> for ExportError {
    fn from(error: WriteError) -> Self {
        match error {
            WriteError::Log(error) => Self::Log(error),
            WriteError::Objects(error) => Self::Objects(error),
            WriteError::Encode(error) => Self::Encode(error),
            WriteError::Store(error) => Self::Store(error),
            WriteError::Format(error) => Self::Format(error),
            WriteError::Stopped => {
                Self::Store(BundleStoreError("the export was stopped".to_owned()))
            }
        }
    }
}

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
