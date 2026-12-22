//! Backups over the in-process adapters and the OCI format (ADR 0071): increments, full backups,
//! pruning, the schedule's lease, and a backup imported again.

use std::sync::Arc;
use std::time::Duration;

use adapter_memory::{
    MemoryBundleDestination, MemoryBundleStore, MemoryChangesetLog, MemoryDerivedData,
    MemoryObjectStore, MemoryRepositoryDirectory,
};
use adapter_oci::OciBundleFormat;
use app::domain::source::address::Address;
use app::domain::source::changeset::{Change, Changeset};
use app::domain::source::file::{File, FileKind};
use app::domain::tenancy::deletion::Deletion;
use app::domain::tenancy::name::{OrganisationName, RepositoryName};
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::source::changeset_log::{ChangesetLog, Ref};
use app::port::driven::source::object_store::ObjectStore;
use app::port::driven::tenancy::backup_schedule::BackupSchedule;
use app::port::driven::tenancy::bundle_format::BundleFormat;
use app::port::driven::tenancy::bundle_store::{BundleFile, BundleStore};
use app::port::driven::tenancy::repository_directory::RepositoryDirectory;
use app::use_case::tenancy::backup_bundle::{BackedUp, Backup};
use app::use_case::tenancy::backups::{BackUpError, BackupSettings, Backups, Swept};
use app::use_case::tenancy::bundle_writing::Unstopped;
use app::use_case::tenancy::import_bundle::Import;
use app::use_case::tenancy::prune_bundles::Prune;
use chunking::ChunkList;
use test_support::contract::At;

const DAY: i64 = 86_400;
/// 2026-01-01T00:00:00Z.
const START: i64 = 1_767_225_600;

#[cfg(test)]
fn organisation() -> OrganisationName {
    "acme".parse().unwrap()
}

#[cfg(test)]
fn name(text: &str) -> RepositoryName {
    text.parse().unwrap()
}

/// The ports of one deployment, holding `acme/widgets`.
#[cfg(test)]
struct Deployment {
    directory: Arc<MemoryRepositoryDirectory>,
    log: Arc<MemoryChangesetLog>,
    derived: MemoryDerivedData,
    objects: Arc<MemoryObjectStore>,
    id: RepositoryId,
}

#[cfg(test)]
impl Deployment {
    async fn new() -> Self {
        let directory = Arc::new(MemoryRepositoryDirectory::default());
        directory
            .create_organisation(&organisation())
            .await
            .unwrap();
        let id = directory
            .create_repository(&organisation(), &name("widgets"))
            .await
            .unwrap();
        Self {
            directory,
            log: Arc::default(),
            derived: MemoryDerivedData::default(),
            objects: Arc::default(),
            id,
        }
    }

    /// Lands a changeset writing `content` at `path` as `kind` on `main` and `last-green`.
    async fn land(&self, path: &str, content: &[u8], kind: FileKind) -> Address {
        let object = self.objects.put(self.id, content.to_vec()).await.unwrap();
        self.land_file(
            path,
            File {
                chunked: false,
                kind,
                content: object,
            },
        )
        .await
    }

    async fn land_file(&self, path: &str, file: File) -> Address {
        let head = self.log.read_ref(self.id, Ref::Main).await.unwrap();
        let changeset = Changeset {
            parents: head.into_iter().collect(),
            author: "ada".to_owned(),
            timestamp: 1,
            message: "change".to_owned(),
            changes: [(path.parse().unwrap(), Change::File(file))].into(),
        };
        let next = self.log.append(self.id, changeset).await.unwrap();
        self.move_main(next).await;
        next
    }

    async fn move_main(&self, to: Address) {
        for reference in [Ref::Main, Ref::LastGreen] {
            let head = self.log.read_ref(self.id, reference.clone()).await.unwrap();
            self.log
                .compare_and_swap(self.id, reference, head, to)
                .await
                .unwrap();
        }
    }

    async fn backup(&self, store: &MemoryBundleStore, increments: u32, now: i64) -> BackedUp {
        Backup {
            directory: self.directory.as_ref(),
            log: self.log.as_ref(),
            objects: self.objects.as_ref(),
            store,
            format: &OciBundleFormat,
            layer_limit: u64::MAX,
            increments,
            codehub_version: "test",
            progress: &Unstopped,
        }
        .run(self.id, now)
        .await
        .unwrap()
    }

    async fn import(&self, store: &MemoryBundleStore, repository: &str) -> RepositoryId {
        Import {
            directory: self.directory.as_ref(),
            log: self.log.as_ref(),
            derived: &self.derived,
            objects: self.objects.as_ref(),
            store,
            format: &OciBundleFormat,
        }
        .run(&organisation(), &name(repository), None)
        .await
        .unwrap()
    }

    fn backups(&self, destination: &Arc<MemoryBundleDestination>, now: i64) -> Backups<At> {
        Backups {
            schedule: Arc::new(self.directory.backups()),
            destination: destination.clone(),
            directory: self.directory.clone(),
            log: self.log.clone(),
            objects: self.objects.clone(),
            format: Arc::new(OciBundleFormat),
            settings: BackupSettings {
                interval: Duration::from_secs(86_400),
                increments: 30,
                retention: Duration::from_secs(30 * 86_400),
                layer_limit: u64::MAX,
                codehub_version: "test".to_owned(),
            },
            environment: Arc::new(At(now)),
        }
    }
}

/// The layer counts of the bundles in `store`, oldest first.
#[cfg(test)]
async fn layers(store: &MemoryBundleStore) -> Vec<usize> {
    let Some(index) = store.read(BundleFile::Index).await.unwrap() else {
        return Vec::new();
    };
    let mut counts = Vec::new();
    for bundle in OciBundleFormat.bundles(&index).unwrap() {
        let bytes = store
            .read(BundleFile::Blob(bundle.digest))
            .await
            .unwrap()
            .unwrap();
        counts.push(OciBundleFormat.read_manifest(&bytes).unwrap().layers.len());
    }
    counts
}

#[tokio::test]
async fn a_backup_after_a_landing_adds_one_layer_and_imports_with_both() {
    let deployment = Deployment::new().await;
    let first = deployment.land("one", b"one", FileKind::Regular).await;
    let store = MemoryBundleStore::default();
    assert_eq!(deployment.backup(&store, 30, START).await, BackedUp::Full);
    let second = deployment.land("two", b"two", FileKind::Regular).await;

    assert_eq!(
        deployment.backup(&store, 30, START + DAY).await,
        BackedUp::Increment
    );

    assert_eq!(layers(&store).await, vec![1, 2]);
    let imported = deployment.import(&store, "copy").await;
    assert_eq!(
        deployment.log.read_ref(imported, Ref::Main).await.unwrap(),
        Some(second)
    );
    let parent = deployment.log.get(imported, second).await.unwrap().parents;
    assert_eq!(parent, vec![first]);
}

#[tokio::test]
async fn nothing_new_writes_no_bundle() {
    let deployment = Deployment::new().await;
    deployment.land("one", b"one", FileKind::Regular).await;
    let store = MemoryBundleStore::default();
    deployment.backup(&store, 30, START).await;
    let files = store.files().len();

    assert_eq!(
        deployment.backup(&store, 30, START + DAY).await,
        BackedUp::Unchanged
    );
    assert_eq!(store.files().len(), files);
    assert_eq!(layers(&store).await, vec![1]);
}

#[tokio::test]
async fn main_moved_back_is_backed_up_in_full() {
    let deployment = Deployment::new().await;
    let first = deployment.land("one", b"one", FileKind::Regular).await;
    deployment.land("two", b"two", FileKind::Regular).await;
    let store = MemoryBundleStore::default();
    deployment.backup(&store, 30, START).await;
    deployment.move_main(first).await;

    assert_eq!(
        deployment.backup(&store, 30, START + DAY).await,
        BackedUp::Full
    );
}

#[tokio::test]
async fn the_increment_past_the_limit_is_full() {
    let deployment = Deployment::new().await;
    let store = MemoryBundleStore::default();
    let mut taken = Vec::new();
    for (day, content) in [b"a", b"b", b"c", b"d"].iter().enumerate() {
        deployment.land("file", *content, FileKind::Regular).await;
        let now = START + DAY * i64::try_from(day).unwrap();
        taken.push(deployment.backup(&store, 2, now).await);
    }

    assert_eq!(
        taken,
        vec![
            BackedUp::Full,
            BackedUp::Increment,
            BackedUp::Increment,
            BackedUp::Full
        ]
    );
}

#[tokio::test]
async fn pruning_keeps_the_young_bundles_and_the_blobs_they_name() {
    let deployment = Deployment::new().await;
    let store = MemoryBundleStore::default();
    for (day, content) in [b"a", b"b", b"c"].iter().enumerate() {
        deployment.land("file", *content, FileKind::Regular).await;
        let now = START + DAY * i64::try_from(day).unwrap();
        deployment.backup(&store, 30, now).await;
    }
    let format = OciBundleFormat;
    let prune = Prune {
        store: &store,
        format: &format,
    };

    let pruned = prune.run(START + DAY, true).await.unwrap();

    assert_eq!((pruned.removed, pruned.left), (1, 2));
    assert_eq!(layers(&store).await, vec![2, 3]);
    // The newest bundle still imports whole: the layers it shares with the one removed stayed.
    let imported = deployment.import(&store, "copy").await;
    assert_eq!(
        deployment.log.read_ref(imported, Ref::Main).await.unwrap(),
        deployment
            .log
            .read_ref(deployment.id, Ref::Main)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn pruning_an_old_layout_keeps_its_newest_bundle_unless_told_not_to() {
    let deployment = Deployment::new().await;
    let store = MemoryBundleStore::default();
    deployment.land("file", b"a", FileKind::Regular).await;
    deployment.backup(&store, 30, START).await;
    let format = OciBundleFormat;
    let prune = Prune {
        store: &store,
        format: &format,
    };

    let kept = prune.run(START + 60 * DAY, true).await.unwrap();
    assert_eq!((kept.removed, kept.left), (0, 1));

    let emptied = prune.run(START + 60 * DAY, false).await.unwrap();
    assert_eq!((emptied.removed, emptied.left), (1, 0));
    assert_eq!(store.files(), Vec::new());
}

#[tokio::test]
async fn two_workers_never_back_up_one_repository_at_once() {
    let deployment = Deployment::new().await;
    deployment.land("one", b"one", FileKind::Regular).await;
    let destination = Arc::new(MemoryBundleDestination::default());
    let (one, other) = (
        deployment.backups(&destination, START),
        deployment.backups(&destination, START),
    );

    let swept = tokio::join!(one.pass(), other.pass());

    assert!(matches!(
        swept,
        (Swept::Done, Swept::Idle) | (Swept::Idle, Swept::Done)
    ));
    assert_eq!(layers(&destination.of(deployment.id)).await, vec![1]);
    // Due again once the interval has passed.
    assert_eq!(one.pass().await, Swept::Idle);
    assert_eq!(
        deployment.backups(&destination, START + DAY).pass().await,
        Swept::Done
    );
}

#[tokio::test]
async fn a_deleted_repository_is_no_longer_backed_up_but_keeps_its_newest_bundle() {
    let deployment = Deployment::new().await;
    deployment.land("one", b"one", FileKind::Regular).await;
    let destination = Arc::new(MemoryBundleDestination::default());
    assert_eq!(
        deployment.backups(&destination, START).pass().await,
        Swept::Done
    );
    deployment
        .directory
        .delete_repository(
            &organisation(),
            &name("widgets"),
            &Deletion {
                at: START,
                by: app::domain::access::principal::PrincipalId::new_v7(0, [0; 10]),
            },
        )
        .await
        .unwrap();
    deployment.land("two", b"two", FileKind::Regular).await;

    let later = START + 60 * DAY;
    assert_eq!(
        deployment.backups(&destination, later).pass().await,
        Swept::Done
    );
    assert_eq!(layers(&destination.of(deployment.id)).await, vec![1]);
}

#[tokio::test]
async fn a_backup_holds_chunked_files_and_symbolic_links() {
    let deployment = Deployment::new().await;
    let bytes: Vec<u8> = (0..9 * 1024 * 1024_u32)
        .map(|at| u8::try_from(at % 251).unwrap())
        .collect();
    let list = ChunkList::of(bytes.as_slice()).unwrap();
    for (offset, chunk) in list.placed() {
        let start = usize::try_from(offset).unwrap();
        let end = start + chunk.length as usize;
        deployment
            .objects
            .put(deployment.id, bytes.get(start..end).unwrap().to_vec())
            .await
            .unwrap();
    }
    let content = deployment
        .objects
        .put(deployment.id, list.encode())
        .await
        .unwrap();
    deployment
        .land_file(
            "large",
            File {
                chunked: true,
                kind: FileKind::Regular,
                content,
            },
        )
        .await;
    let link = deployment.land("link", b"large", FileKind::Symlink).await;
    let store = MemoryBundleStore::default();
    deployment.backup(&store, 30, START).await;

    let imported = deployment.import(&store, "copy").await;

    let changeset = deployment.log.get(imported, link).await.unwrap();
    let Some(Change::File(file)) = changeset.changes.values().next() else {
        panic!("a file was written");
    };
    assert_eq!(file.kind, FileKind::Symlink);
    assert_eq!(
        deployment
            .objects
            .get(imported, file.content)
            .await
            .unwrap(),
        b"large".to_vec()
    );
    for chunk in list.chunks() {
        let address = Address::from_digest(chunk.digest);
        assert_eq!(
            deployment.objects.get(imported, address).await,
            deployment.objects.get(deployment.id, address).await
        );
    }
}

#[tokio::test]
async fn an_operator_backs_a_repository_up_now_unless_a_worker_holds_it() {
    let deployment = Deployment::new().await;
    deployment.land("one", b"one", FileKind::Regular).await;
    let destination = Arc::new(MemoryBundleDestination::default());
    let backups = deployment.backups(&destination, START);
    let held = backups.schedule.claim(START, 60).await.unwrap().unwrap();

    assert_eq!(backups.back_up(deployment.id).await, Err(BackUpError::Held));
    backups.schedule.finish(&held, START + DAY).await.unwrap();

    assert_eq!(
        backups.back_up(deployment.id).await,
        Ok(Some(BackedUp::Full))
    );
    assert_eq!(layers(&destination.of(deployment.id)).await, vec![1]);
}
