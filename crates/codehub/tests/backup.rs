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
use app::use_case::tenancy::backup_bundle::{BackedUp, Backup, BackupError};
use app::use_case::tenancy::backups::{BackUpError, BackupSettings, Backups, Swept};
use app::use_case::tenancy::bundle_writing::{Progress, Unstopped};
use app::use_case::tenancy::import_bundle::Import;
use app::use_case::tenancy::prune_bundles::{Prune, PruneError, Pruned};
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

    async fn backup(&self, store: &dyn BundleStore, increments: u32, now: i64) -> BackedUp {
        self.try_backup(store, self.id, increments, now)
            .await
            .unwrap()
    }

    async fn try_backup(
        &self,
        store: &dyn BundleStore,
        repository: RepositoryId,
        increments: u32,
        now: i64,
    ) -> Result<BackedUp, BackupError> {
        let installation = self.installation().await;
        Backup {
            directory: self.directory.as_ref(),
            log: self.log.as_ref(),
            objects: self.objects.as_ref(),
            store,
            format: &OciBundleFormat,
            layer_limit: u64::MAX,
            increments,
            codehub_version: "test",
            installation: &installation,
            progress: &Unstopped,
        }
        .run(repository, now)
        .await
    }

    /// The value this deployment's installation keeps for itself.
    async fn installation(&self) -> String {
        self.directory.backups().installation().await.unwrap()
    }

    /// Prunes `store` at `now` to a retention of 30 days, as this deployment's installation.
    async fn prune(
        &self,
        store: &dyn BundleStore,
        now: i64,
        keep_newest: bool,
    ) -> Result<Pruned, PruneError> {
        self.prune_with(store, now, now - 30 * DAY, keep_newest, &Unstopped)
            .await
    }

    async fn prune_with(
        &self,
        store: &dyn BundleStore,
        now: i64,
        before: i64,
        keep_newest: bool,
        progress: &dyn Progress,
    ) -> Result<Pruned, PruneError> {
        let installation = self.installation().await;
        Prune {
            store,
            format: &OciBundleFormat,
            installation: &installation,
            progress,
        }
        .run(now, before, keep_newest)
        .await
    }

    async fn import(&self, store: &dyn BundleStore, repository: &str) -> RepositoryId {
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
        self.backups_in(destination, At(now))
    }

    fn backups_in<E>(
        &self,
        destination: &Arc<MemoryBundleDestination>,
        environment: E,
    ) -> Backups<E> {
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
                retention: Some(Duration::from_secs(30 * 86_400)),
                layer_limit: u64::MAX,
                codehub_version: "test".to_owned(),
            },
            environment: Arc::new(environment),
        }
    }
}

/// The layer counts of the bundles in `store`, oldest first.
#[cfg(test)]
async fn layers(store: &dyn BundleStore) -> Vec<usize> {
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
    let pruned = deployment
        .prune_with(&store, START + 60 * DAY, START + DAY, true, &Unstopped)
        .await
        .unwrap();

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
    let kept = deployment
        .prune_with(&store, START + 60 * DAY, START + 60 * DAY, true, &Unstopped)
        .await
        .unwrap();
    assert_eq!((kept.removed, kept.left), (0, 1));

    let emptied = deployment
        .prune_with(
            &store,
            START + 60 * DAY,
            START + 60 * DAY,
            false,
            &Unstopped,
        )
        .await
        .unwrap();
    assert_eq!((emptied.removed, emptied.left, emptied.held), (1, 0, 0));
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
    assert_eq!(
        layers(destination.of(deployment.id).as_ref()).await,
        vec![1]
    );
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
    assert_eq!(
        layers(destination.of(deployment.id).as_ref()).await,
        vec![1]
    );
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
    assert_eq!(
        layers(destination.of(deployment.id).as_ref()).await,
        vec![1]
    );
}

/// A progress that says to stop, as a lost claim does.
#[cfg(test)]
struct Lost;

#[async_trait::async_trait]
impl Progress for Lost {
    async fn proceed(&self) -> bool {
        false
    }
}

/// A prune that has lost its claim, as one stalled past the lease has, writes and removes
/// nothing: not the index, not a bundle's blob, not a blob no bundle names.
#[tokio::test]
async fn a_prune_that_lost_its_claim_writes_and_removes_nothing() {
    let deployment = Deployment::new().await;
    let store = MemoryBundleStore::default();
    for (day, content) in [b"a", b"b"].iter().enumerate() {
        deployment.land("file", *content, FileKind::Regular).await;
        let now = START + DAY * i64::try_from(day).unwrap();
        deployment.backup(&store, 0, now).await;
    }
    store
        .write(
            BundleFile::Blob(Address::of(b"unnamed")),
            b"unnamed".to_vec(),
        )
        .await
        .unwrap();
    let before = store.files();

    let pruned = deployment
        .prune_with(&store, START + 60 * DAY, START + 60 * DAY, false, &Lost)
        .await;

    assert!(matches!(pruned, Err(PruneError::Stopped)));
    assert_eq!(store.files(), before);
}

/// A progress that, the first time it is told, backs the repository up into the layout, as a
/// worker holding the claim since does.
#[cfg(test)]
struct Interloper<'a> {
    deployment: &'a Deployment,
    store: &'a MemoryBundleStore,
    at: i64,
    done: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl Progress for Interloper<'_> {
    async fn proceed(&self) -> bool {
        if !self.done.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.deployment
                .land("late", b"late", FileKind::Regular)
                .await;
            self.deployment.backup(self.store, 30, self.at).await;
        }
        true
    }
}

/// A prune writes the index only over the one it read: a backup that lands meanwhile stays in the
/// layout and imports whole.
#[tokio::test]
async fn a_prune_never_writes_over_an_index_a_backup_wrote_meanwhile() {
    let deployment = Deployment::new().await;
    let store = MemoryBundleStore::default();
    deployment.land("file", b"a", FileKind::Regular).await;
    deployment.backup(&store, 0, START).await;
    deployment.land("file", b"b", FileKind::Regular).await;
    deployment.backup(&store, 0, START + DAY).await;
    let later = START + 60 * DAY;
    let interloper = Interloper {
        deployment: &deployment,
        store: &store,
        at: later,
        done: std::sync::atomic::AtomicBool::new(false),
    };

    let pruned = deployment
        .prune_with(&store, later, later - 30 * DAY, true, &interloper)
        .await;

    assert!(matches!(pruned, Err(PruneError::Changed)));
    assert_eq!(layers(&store).await.len(), 3);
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

/// A blob no bundle names is removed only once it was written a day before: one written since
/// may be a backup's that has yet to write its index.
#[tokio::test]
async fn a_blob_no_bundle_names_is_left_for_a_day() {
    let deployment = Deployment::new().await;
    let store = MemoryBundleStore::default();
    deployment.land("file", b"a", FileKind::Regular).await;
    deployment.backup(&store, 30, START).await;
    let later = START + 60 * DAY;
    let (old, young) = (Address::of(b"old"), Address::of(b"young"));
    store.write_at(later - 2 * DAY);
    store
        .write(BundleFile::Blob(old), b"old".to_vec())
        .await
        .unwrap();
    store.write_at(later - 60);
    store
        .write(BundleFile::Blob(young), b"young".to_vec())
        .await
        .unwrap();

    let pruned = deployment.prune(&store, later, true).await.unwrap();

    assert_eq!((pruned.left, pruned.held), (1, 1));
    assert_eq!(store.read(BundleFile::Blob(old)).await.unwrap(), None);
    assert_eq!(
        store.read(BundleFile::Blob(young)).await.unwrap(),
        Some(b"young".to_vec())
    );
}

/// The clock of [`slow_objects`]: a minute passes with each object read.
#[cfg(test)]
#[derive(Clone)]
struct Clock(Arc<std::sync::atomic::AtomicI64>);

#[cfg(test)]
impl Clock {
    fn elapsed(&self) -> i64 {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(test)]
impl app::use_case::environment::BackgroundEnvironment for Clock {
    fn now(&self) -> i64 {
        START + self.elapsed()
    }

    fn monotonic(&self) -> Duration {
        Duration::from_secs(u64::try_from(self.elapsed()).unwrap())
    }

    fn sleep(&self, _duration: Duration) -> impl Future<Output = ()> + Send {
        std::future::pending()
    }

    fn log(&self, line: &str) {
        eprintln!("{line}");
    }
}

/// Objects read a minute each; at the sixteenth minute, past the lease, a second worker tries to
/// claim the repository.
#[cfg(test)]
struct SlowObjects {
    inner: Arc<MemoryObjectStore>,
    clock: Clock,
    rival: Arc<dyn BackupSchedule>,
    repository: RepositoryId,
    rival_claimed: std::sync::Mutex<Option<bool>>,
}

#[cfg(test)]
#[async_trait::async_trait]
impl ObjectStore for SlowObjects {
    async fn written(
        &self,
        repository: RepositoryId,
        after: Option<Address>,
        limit: usize,
    ) -> Result<
        Vec<app::port::driven::source::object_store::Written>,
        app::port::driven::source::object_store::ObjectStoreError,
    > {
        self.inner.written(repository, after, limit).await
    }

    async fn remove(
        &self,
        repository: RepositoryId,
        addresses: &[Address],
    ) -> Result<(), app::port::driven::source::object_store::ObjectStoreError> {
        self.inner.remove(repository, addresses).await
    }

    async fn put(
        &self,
        repository: RepositoryId,
        bytes: Vec<u8>,
    ) -> Result<Address, app::port::driven::source::object_store::ObjectStoreError> {
        self.inner.put(repository, bytes).await
    }

    async fn get(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<Vec<u8>, app::port::driven::source::object_store::ObjectStoreError> {
        let elapsed = self
            .clock
            .0
            .fetch_add(60, std::sync::atomic::Ordering::SeqCst)
            + 60;
        let untried = self
            .rival_claimed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_none();
        if elapsed >= 16 * 60 && untried {
            let claimed = self
                .rival
                .claim_repository(self.repository, START + elapsed, 15 * 60)
                .await;
            *self
                .rival_claimed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(matches!(claimed, Ok(Some(_))));
        }
        self.inner.get(repository, address).await
    }

    async fn size(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<u64, app::port::driven::source::object_store::ObjectStoreError> {
        self.inner.size(repository, address).await
    }

    async fn exists(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<bool, app::port::driven::source::object_store::ObjectStoreError> {
        self.inner.exists(repository, address).await
    }

    async fn upload_grant(
        &self,
        repository: RepositoryId,
        address: Address,
        size: u64,
    ) -> Result<
        app::port::driven::source::object_store::Grant,
        app::port::driven::source::object_store::ObjectStoreError,
    > {
        self.inner.upload_grant(repository, address, size).await
    }

    async fn download_grant(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<
        app::port::driven::source::object_store::Grant,
        app::port::driven::source::object_store::ObjectStoreError,
    > {
        self.inner.download_grant(repository, address).await
    }

    async fn remove_batch(
        &self,
        repository: RepositoryId,
    ) -> Result<u64, app::port::driven::source::object_store::ObjectStoreError> {
        self.inner.remove_batch(repository).await
    }
}

/// A repository whose first layer takes longer than the lease to gather is still backed up: the
/// claim is renewed between the reads, so no second worker takes it meanwhile.
#[tokio::test]
async fn a_backup_longer_than_its_lease_keeps_its_claim() {
    let deployment = Deployment::new().await;
    for file in 0..20 {
        let content = format!("file {file}");
        deployment
            .land(
                &format!("file-{file}"),
                content.as_bytes(),
                FileKind::Regular,
            )
            .await;
    }
    let destination = Arc::new(MemoryBundleDestination::default());
    let clock = Clock(Arc::default());
    let objects = Arc::new(SlowObjects {
        inner: deployment.objects.clone(),
        clock: clock.clone(),
        rival: Arc::new(deployment.directory.backups()),
        repository: deployment.id,
        rival_claimed: std::sync::Mutex::new(None),
    });
    let backups = Backups {
        objects: objects.clone(),
        ..deployment.backups_in(&destination, clock.clone())
    };

    assert_eq!(backups.pass().await, Swept::Done);

    assert!(clock.elapsed() >= 20 * 60);
    assert_eq!(*objects.rival_claimed.lock().unwrap(), Some(false));
    assert_eq!(
        layers(destination.of(deployment.id).as_ref()).await,
        vec![1]
    );
}

/// The layers of `store`'s newest bundle.
#[cfg(test)]
async fn newest_layers(store: &MemoryBundleStore) -> Vec<Address> {
    let index = store.read(BundleFile::Index).await.unwrap().unwrap();
    let newest = *OciBundleFormat.bundles(&index).unwrap().last().unwrap();
    let manifest = store
        .read(BundleFile::Blob(newest.digest))
        .await
        .unwrap()
        .unwrap();
    OciBundleFormat
        .read_manifest(&manifest)
        .unwrap()
        .layers
        .iter()
        .map(|layer| layer.digest)
        .collect()
}

/// A base missing a layer is no base: the next backup is full, and imports whole.
#[tokio::test]
async fn a_base_missing_a_layer_makes_the_next_backup_full() {
    let deployment = Deployment::new().await;
    deployment.land("one", b"one", FileKind::Regular).await;
    let store = MemoryBundleStore::default();
    deployment.backup(&store, 30, START).await;
    for layer in newest_layers(&store).await {
        store.remove(BundleFile::Blob(layer)).await.unwrap();
    }
    deployment.land("two", b"two", FileKind::Regular).await;

    assert_eq!(
        deployment.backup(&store, 30, START + DAY).await,
        BackedUp::Full
    );
    let imported = deployment.import(&store, "copy").await;
    assert_eq!(
        deployment.log.read_ref(imported, Ref::Main).await.unwrap(),
        deployment
            .log
            .read_ref(deployment.id, Ref::Main)
            .await
            .unwrap()
    );
    // Nor is a broken base taken as holding the refs already.
    for layer in newest_layers(&store).await {
        store.remove(BundleFile::Blob(layer)).await.unwrap();
    }
    assert_eq!(
        deployment.backup(&store, 30, START + 2 * DAY).await,
        BackedUp::Full
    );
}

/// A base whose manifest does not decode is no base either: the next backup is full.
#[tokio::test]
async fn a_base_whose_manifest_does_not_decode_makes_the_next_backup_full() {
    let deployment = Deployment::new().await;
    deployment.land("one", b"one", FileKind::Regular).await;
    let store = MemoryBundleStore::default();
    deployment.backup(&store, 30, START).await;
    let index = store.read(BundleFile::Index).await.unwrap().unwrap();
    let newest = *OciBundleFormat.bundles(&index).unwrap().last().unwrap();
    store
        .write(BundleFile::Blob(newest.digest), b"not a manifest".to_vec())
        .await
        .unwrap();
    deployment.land("two", b"two", FileKind::Regular).await;

    assert_eq!(
        deployment.backup(&store, 30, START + DAY).await,
        BackedUp::Full
    );
}

/// A layout that answers nothing for a blob fails the backup rather than making it full: it is
/// tried again once the store answers.
#[cfg(test)]
struct Unanswering<'a>(&'a MemoryBundleStore);

#[async_trait::async_trait]
impl BundleStore for Unanswering<'_> {
    async fn read(
        &self,
        file: BundleFile,
    ) -> Result<Option<Vec<u8>>, app::port::driven::tenancy::bundle_store::BundleStoreError> {
        match file {
            BundleFile::Blob(_) => Err(app::port::driven::tenancy::bundle_store::BundleStoreError(
                "the store did not answer".to_owned(),
            )),
            BundleFile::Marker | BundleFile::Index => self.0.read(file).await,
        }
    }

    async fn write(
        &self,
        file: BundleFile,
        bytes: Vec<u8>,
    ) -> Result<(), app::port::driven::tenancy::bundle_store::BundleStoreError> {
        self.0.write(file, bytes).await
    }

    async fn replace(
        &self,
        file: BundleFile,
        expected: Option<&[u8]>,
        bytes: Vec<u8>,
    ) -> Result<bool, app::port::driven::tenancy::bundle_store::BundleStoreError> {
        self.0.replace(file, expected, bytes).await
    }

    async fn blobs(
        &self,
    ) -> Result<
        Vec<app::port::driven::tenancy::bundle_store::StoredBlob>,
        app::port::driven::tenancy::bundle_store::BundleStoreError,
    > {
        self.0.blobs().await
    }

    async fn remove(
        &self,
        file: BundleFile,
    ) -> Result<(), app::port::driven::tenancy::bundle_store::BundleStoreError> {
        self.0.remove(file).await
    }
}

#[tokio::test]
async fn a_layout_that_does_not_answer_fails_the_backup() {
    let deployment = Deployment::new().await;
    deployment.land("one", b"one", FileKind::Regular).await;
    let store = MemoryBundleStore::default();
    deployment.backup(&store, 30, START).await;
    deployment.land("two", b"two", FileKind::Regular).await;
    let before = store.files();

    let backed_up = deployment
        .try_backup(&Unanswering(&store), deployment.id, 30, START + DAY)
        .await;

    assert!(matches!(backed_up, Err(BackupError::Write(_))));
    assert_eq!(layers(&store).await, vec![1]);
    assert_eq!(
        store.read(BundleFile::Index).await.unwrap(),
        before
            .iter()
            .find(|(file, _)| *file == BundleFile::Index)
            .map(|(_, bytes)| bytes.clone())
    );
}

/// A new installation, rebuilt with a new database and pointed at the old destination, finds its
/// repository's identifier taken by the old installation's layout: it neither backs up into it
/// nor prunes it.
#[tokio::test]
async fn a_new_installation_never_writes_or_prunes_an_old_one_s_layout() {
    let old = Deployment::new().await;
    old.land("one", b"one", FileKind::Regular).await;
    let destination = Arc::new(MemoryBundleDestination::default());
    assert_eq!(old.backups(&destination, START).pass().await, Swept::Done);
    let new = Deployment::new().await;
    assert_eq!(new.id, old.id);
    new.land("other", b"other", FileKind::Regular).await;
    let layout = destination.of(old.id);
    let before = layout.files();

    let backed_up = new
        .backups(&destination, START + 60 * DAY)
        .back_up(new.id)
        .await;
    let pruned = new.prune(layout.as_ref(), START + 60 * DAY, false).await;

    let Err(BackUpError::Failed(reason)) = backed_up else {
        panic!("the backup was refused");
    };
    assert!(reason.contains("another installation"), "{reason}");
    assert!(matches!(pruned, Err(PruneError::OtherInstallation(_))));
    assert_eq!(layout.files(), before);
}

/// A layout holding another repository's bundles is refused, with nothing written.
#[tokio::test]
async fn a_layout_of_another_repository_is_refused() {
    let deployment = Deployment::new().await;
    deployment.land("one", b"one", FileKind::Regular).await;
    let store = MemoryBundleStore::default();
    deployment.backup(&store, 30, START).await;
    let other = deployment
        .directory
        .create_repository(&organisation(), &name("gadgets"))
        .await
        .unwrap();
    let before = store.files();

    let backed_up = deployment.try_backup(&store, other, 30, START + DAY).await;

    assert!(matches!(backed_up, Err(BackupError::OtherRepository(id)) if id == deployment.id));
    assert_eq!(store.files(), before);
}

/// A purged repository's layout is emptied once its backups are past the retention, and its
/// schedule forgets it then, so that it is never claimed again.
#[tokio::test]
async fn a_purged_repository_s_layout_is_emptied_and_then_forgotten() {
    let deployment = Deployment::new().await;
    deployment.land("one", b"one", FileKind::Regular).await;
    let destination = Arc::new(MemoryBundleDestination::default());
    assert_eq!(
        deployment.backups(&destination, START).pass().await,
        Swept::Done
    );
    purge(&deployment).await;

    let later = START + 60 * DAY;
    assert_eq!(
        deployment.backups(&destination, later).pass().await,
        Swept::Done
    );

    assert_eq!(destination.of(deployment.id).files(), Vec::new());
    assert_eq!(
        deployment
            .backups(&destination, later + 2 * DAY)
            .pass()
            .await,
        Swept::Idle
    );
}

/// Deletes and purges the deployment's repository.
#[cfg(test)]
async fn purge(deployment: &Deployment) {
    use app::port::driven::tenancy::directory_purge::{DirectoryPurge, DueBefore};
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
    let purge = deployment.directory.purge();
    let claim = purge
        .claim(
            DueBefore {
                deletion: START + 1,
                import_progress: 0,
            },
            START + DAY,
            60,
        )
        .await
        .unwrap()
        .unwrap();
    purge
        .remove_repository(deployment.id, claim.token)
        .await
        .unwrap();
}

/// A store whose index is never written, as a destination that fails the last write of a first
/// backup leaves it.
#[cfg(test)]
struct NoIndex<'a>(&'a MemoryBundleStore);

#[async_trait::async_trait]
impl BundleStore for NoIndex<'_> {
    async fn read(
        &self,
        file: BundleFile,
    ) -> Result<Option<Vec<u8>>, app::port::driven::tenancy::bundle_store::BundleStoreError> {
        self.0.read(file).await
    }

    async fn write(
        &self,
        file: BundleFile,
        bytes: Vec<u8>,
    ) -> Result<(), app::port::driven::tenancy::bundle_store::BundleStoreError> {
        self.0.write(file, bytes).await
    }

    async fn replace(
        &self,
        _: BundleFile,
        _: Option<&[u8]>,
        _: Vec<u8>,
    ) -> Result<bool, app::port::driven::tenancy::bundle_store::BundleStoreError> {
        Err(app::port::driven::tenancy::bundle_store::BundleStoreError(
            "the index was not written".to_owned(),
        ))
    }

    async fn blobs(
        &self,
    ) -> Result<
        Vec<app::port::driven::tenancy::bundle_store::StoredBlob>,
        app::port::driven::tenancy::bundle_store::BundleStoreError,
    > {
        self.0.blobs().await
    }

    async fn remove(
        &self,
        file: BundleFile,
    ) -> Result<(), app::port::driven::tenancy::bundle_store::BundleStoreError> {
        self.0.remove(file).await
    }
}

/// The blobs of a first backup that never wrote its index go once the layout is emptied.
#[tokio::test]
async fn a_layout_with_no_index_is_emptied_of_its_blobs() {
    let deployment = Deployment::new().await;
    deployment.land("one", b"one", FileKind::Regular).await;
    let store = MemoryBundleStore::default();
    assert!(
        deployment
            .try_backup(&NoIndex(&store), deployment.id, 30, START)
            .await
            .is_err()
    );
    assert_ne!(store.files(), Vec::new());

    let pruned = deployment
        .prune(&store, START + 60 * DAY, false)
        .await
        .unwrap();

    assert_eq!((pruned.left, pruned.held), (0, 0));
    assert_eq!(store.files(), Vec::new());
}

/// An operator's backup with no retention given prunes nothing.
#[tokio::test]
async fn an_operator_s_backup_without_a_retention_prunes_nothing() {
    let deployment = Deployment::new().await;
    deployment.land("one", b"one", FileKind::Regular).await;
    let destination = Arc::new(MemoryBundleDestination::default());
    deployment
        .backups(&destination, START)
        .back_up(deployment.id)
        .await
        .unwrap();
    deployment.land("two", b"two", FileKind::Regular).await;
    let unpruned = Backups {
        settings: BackupSettings {
            retention: None,
            ..deployment.backups(&destination, START).settings
        },
        ..deployment.backups(&destination, START + 60 * DAY)
    };

    unpruned.back_up(deployment.id).await.unwrap();

    assert_eq!(
        layers(destination.of(deployment.id).as_ref()).await,
        vec![1, 2]
    );
    // With one, the backup past it goes, and the one made a day before stays.
    deployment.land("three", b"three", FileKind::Regular).await;
    deployment
        .backups(&destination, START + 61 * DAY)
        .back_up(deployment.id)
        .await
        .unwrap();
    assert_eq!(
        layers(destination.of(deployment.id).as_ref()).await,
        vec![2, 3]
    );
}

/// An operator's export in a layout is never pruned, nor the blobs it names.
#[tokio::test]
async fn an_export_in_a_layout_is_never_pruned() {
    let deployment = Deployment::new().await;
    deployment.land("one", b"one", FileKind::Regular).await;
    let store = MemoryBundleStore::default();
    app::use_case::tenancy::export_bundle::Export {
        directory: deployment.directory.as_ref(),
        log: deployment.log.as_ref(),
        objects: deployment.objects.as_ref(),
        store: &store,
        format: &OciBundleFormat,
        layer_limit: u64::MAX,
        codehub_version: "test",
    }
    .run(&organisation(), &name("widgets"), START)
    .await
    .unwrap();
    deployment.land("two", b"two", FileKind::Regular).await;
    deployment.backup(&store, 30, START + DAY).await;

    let pruned = deployment
        .prune(&store, START + 60 * DAY, false)
        .await
        .unwrap();

    assert_eq!((pruned.removed, pruned.left), (1, 1));
    let imported = deployment.import(&store, "copy").await;
    assert!(
        deployment
            .log
            .read_ref(imported, Ref::Main)
            .await
            .unwrap()
            .is_some()
    );
}
