//! Export and import over the in-process adapters and the OCI format: a repository exported and
//! imported under another name, and the bundles an import refuses.

use std::sync::Arc;

use adapter_memory::{
    MemoryBundleStore, MemoryChangesetLog, MemoryCommits, MemoryDerivedData, MemoryObjectStore,
    MemoryRepositoryDirectory,
};
use adapter_oci_layout::OciBundleFormat;
use app::domain::ledger::changeset::{Change, Changeset};
use app::domain::organisation::bundle::EntryKind;
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::file::{File, FileKind};
use app::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use app::port::driven::organisation::bundle_format::BundleFormat;
use app::port::driven::organisation::bundle_store::{BundleFile, BundleStore};
use app::port::driven::organisation::repository_directory::{DirectoryError, RepositoryDirectory};
use app::port::driven::store::object_store::ObjectStore;
use app::use_case::organisation::export_bundle::Export;
use app::use_case::organisation::import_bundle::{Import, ImportError};
use chunking::ChunkList;
use test_support::contract::someone;

/// The ports of one deployment.
#[cfg(test)]
#[derive(Default)]
struct Deployment {
    directory: MemoryRepositoryDirectory,
    log: Arc<MemoryChangesetLog>,
    derived: Arc<MemoryDerivedData>,
    objects: MemoryObjectStore,
}

#[cfg(test)]
fn organisation() -> OrganisationName {
    "acme".parse().unwrap()
}

#[cfg(test)]
fn name(text: &str) -> RepositoryName {
    text.parse().unwrap()
}

#[cfg(test)]
impl Deployment {
    /// A deployment holding `acme/widgets` with two changesets on `main`, the first also
    /// `last-green`, imported through no use case.
    async fn with_history() -> (Self, RepositoryId) {
        let deployment = Self::default();
        deployment
            .directory
            .create_organisation(&organisation(), &someone())
            .await
            .unwrap();
        let id = deployment
            .directory
            .create_repository(&organisation(), &name("widgets"))
            .await
            .unwrap();
        let mut parent = None;
        for content in [b"one".as_slice(), b"two"] {
            let object = deployment.objects.put(id, content.to_vec()).await.unwrap();
            let changeset = Changeset {
                parents: parent.into_iter().collect(),
                author: "ada".to_owned(),
                timestamp: 1,
                message: "change".to_owned(),
                changes: [(
                    "file".parse().unwrap(),
                    Change::File(File {
                        chunked: false,
                        kind: FileKind::Regular,
                        content: object,
                    }),
                )]
                .into(),
            };
            let next = deployment.log.append(id, changeset).await.unwrap();
            deployment
                .log
                .compare_and_swap(id, Ref::Main, parent, next)
                .await
                .unwrap();
            if parent.is_none() {
                deployment
                    .log
                    .compare_and_swap(id, Ref::LastGreen, None, next)
                    .await
                    .unwrap();
            }
            parent = Some(next);
        }
        // The source's derived data is not read by an export.
        (deployment, id)
    }

    async fn export(&self, store: &MemoryBundleStore, layer_limit: u64) {
        Export {
            directory: &self.directory,
            log: self.log.as_ref(),
            objects: &self.objects,
            store,
            format: &OciBundleFormat,
            layer_limit,
            codehub_version: "test",
        }
        .run(&organisation(), &name("widgets"), 0)
        .await
        .unwrap();
    }

    async fn import(
        &self,
        store: &MemoryBundleStore,
        repository: &str,
    ) -> Result<RepositoryId, ImportError> {
        Import {
            directory: &self.directory,
            log: self.log.as_ref(),
            derived: self.derived.as_ref(),
            commits: &MemoryCommits::new(
                Arc::clone(&self.log),
                Arc::clone(&self.derived),
                Arc::default(),
            ),
            objects: &self.objects,
            store,
            format: &OciBundleFormat,
        }
        .run(&organisation(), &name(repository), None)
        .await
    }
}

#[tokio::test]
async fn an_imported_repository_has_the_refs_and_content_of_the_exported_one() {
    let (deployment, source) = Deployment::with_history().await;
    let store = MemoryBundleStore::default();
    // A limit of one byte puts every entry in a layer of its own.
    deployment.export(&store, 1).await;

    let imported = deployment.import(&store, "copy").await.unwrap();

    for reference in [Ref::Main, Ref::LastGreen] {
        let head = deployment
            .log
            .read_ref(source, reference.clone())
            .await
            .unwrap();
        let copied = deployment.log.read_ref(imported, reference).await.unwrap();
        assert_eq!(copied, head);
        let changeset = deployment.log.get(imported, copied.unwrap()).await.unwrap();
        for change in changeset.changes.values() {
            let Change::File(file) = change else {
                panic!("a file was written");
            };
            assert_eq!(
                deployment.objects.get(imported, file.content).await,
                deployment.objects.get(source, file.content).await
            );
        }
    }
    assert_eq!(
        deployment
            .directory
            .find_repository(&organisation(), &name("copy"))
            .await,
        Ok(imported)
    );
}

#[tokio::test]
async fn an_imported_chunked_file_has_its_chunks() {
    let (deployment, source) = Deployment::with_history().await;
    let bytes = vec![0_u8; 9 * 1024 * 1024];
    let list = ChunkList::of(bytes.as_slice()).unwrap();
    for (offset, chunk) in list.placed() {
        let start = usize::try_from(offset).unwrap();
        let end = start + chunk.length as usize;
        deployment
            .objects
            .put(source, bytes.get(start..end).unwrap().to_vec())
            .await
            .unwrap();
    }
    let content = deployment.objects.put(source, list.encode()).await.unwrap();
    let head = deployment
        .log
        .read_ref(source, Ref::Main)
        .await
        .unwrap()
        .unwrap();
    let next = deployment
        .log
        .append(
            source,
            Changeset {
                parents: vec![head],
                author: "ada".to_owned(),
                timestamp: 2,
                message: "large".to_owned(),
                changes: [(
                    "large".parse().unwrap(),
                    Change::File(File {
                        chunked: true,
                        kind: FileKind::Regular,
                        content,
                    }),
                )]
                .into(),
            },
        )
        .await
        .unwrap();
    deployment
        .log
        .compare_and_swap(source, Ref::Main, Some(head), next)
        .await
        .unwrap();
    let store = MemoryBundleStore::default();
    deployment.export(&store, u64::MAX).await;

    let imported = deployment.import(&store, "copy").await.unwrap();

    for chunk in list.chunks() {
        let address = Address::from_digest(chunk.digest);
        assert_eq!(
            deployment.objects.get(imported, address).await,
            deployment.objects.get(source, address).await
        );
    }
}

#[tokio::test]
async fn refuses_a_name_that_is_taken() {
    let (deployment, _) = Deployment::with_history().await;
    let store = MemoryBundleStore::default();
    deployment.export(&store, u64::MAX).await;

    assert!(matches!(
        deployment.import(&store, "widgets").await,
        Err(ImportError::Directory(DirectoryError::RepositoryExists(..)))
    ));
}

#[tokio::test]
async fn refuses_a_blob_that_does_not_match_its_digest() {
    let (deployment, _) = Deployment::with_history().await;
    let store = MemoryBundleStore::default();
    deployment.export(&store, u64::MAX).await;
    for (file, mut bytes) in store.files() {
        if matches!(file, BundleFile::Blob(_)) {
            bytes.push(0);
            store.write(file, bytes).await.unwrap();
        }
    }

    assert!(matches!(
        deployment.import(&store, "copy").await,
        Err(ImportError::Corrupt(_))
    ));
}

#[tokio::test]
async fn refuses_an_entry_that_does_not_match_its_name_and_leaves_the_repository_hidden() {
    let (deployment, _) = Deployment::with_history().await;
    let store = MemoryBundleStore::default();
    deployment.export(&store, u64::MAX).await;

    // A layer rewritten with a wrong entry, and the manifest and index rewritten to describe it,
    // so that only the entry's name is wrong.
    let format = OciBundleFormat;
    let index = store.read(BundleFile::Index).await.unwrap().unwrap();
    let found = format.bundle(&index, None).unwrap().unwrap();
    let manifest = store
        .read(BundleFile::Blob(found.digest))
        .await
        .unwrap()
        .unwrap();
    let mut manifest = format.read_manifest(&manifest).unwrap();
    let layer = manifest.layers.first().unwrap().digest;
    let layer = store.read(BundleFile::Blob(layer)).await.unwrap().unwrap();
    let mut entries = format.entries(&layer).unwrap();
    let object = entries
        .iter_mut()
        .find(|entry| entry.kind == EntryKind::Object)
        .unwrap();
    object.bytes = b"tampered".to_vec();
    let tampered = format.layer(&entries).unwrap();
    manifest.layers = vec![app::domain::organisation::bundle::Blob::of(&tampered)];
    let rewritten = format.manifest(&manifest).unwrap();
    let described = app::domain::organisation::bundle::Blob::of(&rewritten);
    for (digest, bytes) in [
        (Address::of(&tampered), tampered),
        (described.digest, rewritten),
    ] {
        store.write(BundleFile::Blob(digest), bytes).await.unwrap();
    }
    let index = format
        .add(
            None,
            described,
            app::domain::organisation::bundle::BundleKind::Export,
            0,
        )
        .unwrap();
    store.write(BundleFile::Index, index).await.unwrap();

    assert!(matches!(
        deployment.import(&store, "copy").await,
        Err(ImportError::Corrupt(_))
    ));
    assert!(matches!(
        deployment
            .directory
            .find_repository(&organisation(), &name("copy"))
            .await,
        Err(DirectoryError::RepositoryNotFound(..))
    ));
}
