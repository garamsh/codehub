//! What a purge may claim, what a claim ends and what a pass removes, through the in-memory
//! adapters.

use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use adapter_memory::{
    DirectoryClock, MemoryDirectoryPurge, MemoryObjectStore, MemoryPackageTarballs,
    MemoryRepositoryDirectory,
};
use app::domain::organisation::deletion::{Deletion, Retention};
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::organisation::repository::RepositoryId;
use app::domain::registry::package::TarballDigest;
use app::domain::store::address::Address;
use app::domain::store::upload::UploadId;
use app::port::driven::organisation::directory_purge::{
    Claim, ClaimToken, Condemned, DirectoryPurge, DirectoryPurgeError, DueBefore,
};
use app::port::driven::organisation::ownership::{Marked, Stamp, StoreMark, StoreMarker};
use app::port::driven::organisation::repository_directory::RepositoryDirectory;
use app::port::driven::registry::package_tarballs::PackageTarballs;
use app::port::driven::registry::repository_images::{
    NameHeld, RepositoryImages, RepositoryImagesError,
};
use app::port::driven::store::object_store::ObjectStore;
use app::use_case::environment::BackgroundEnvironment;
use app::use_case::organisation::ownership::{Claimed, Ownership};
use app::use_case::organisation::purge::{Purged, Purger, late_wait};
use test_support::contract::someone;

/// A time after every claim these tests make has lapsed or been recorded.
const LATER: i64 = i64::MAX / 2;
const LEASE: i64 = 300;
const NOW: i64 = 1_000;

#[cfg(test)]
fn names() -> (OrganisationName, RepositoryName) {
    ("acme".parse().unwrap(), "api".parse().unwrap())
}

#[cfg(test)]
async fn hidden_import() -> (MemoryRepositoryDirectory, RepositoryId) {
    let directory = MemoryRepositoryDirectory::default();
    let (organisation, repository) = names();
    directory
        .create_organisation(&organisation, &someone())
        .await
        .unwrap();
    let id = directory
        .create_hidden_repository(&organisation, &repository)
        .await
        .unwrap();
    (directory, id)
}

#[tokio::test]
async fn an_import_still_making_progress_is_not_claimed() {
    let (directory, _) = hidden_import().await;
    let due = DueBefore {
        deletion: LATER,
        import_progress: 0,
        looked: 0,
    };

    let claimed = directory.purge().claim(due, NOW, LEASE).await.unwrap();

    assert_eq!(claimed, None);
}

#[tokio::test]
async fn claiming_an_abandoned_import_ends_it() {
    let (directory, id) = hidden_import().await;
    let (organisation, name) = names();
    let due = DueBefore {
        deletion: 0,
        import_progress: LATER,
        looked: 0,
    };

    let claimed = directory.purge().claim(due, NOW, LEASE).await.unwrap();

    assert_eq!(
        claimed.map(|claim| claim.condemned),
        Some(Condemned::Repository {
            repository: id,
            organisation,
            name,
            looked: false,
        })
    );
    assert!(directory.record_import_progress(id).await.is_err());
    assert!(directory.reveal_repository(id).await.is_err());
}

#[tokio::test]
async fn a_claimed_deletion_cannot_be_undeleted() {
    let directory = MemoryRepositoryDirectory::default();
    let (organisation, name) = names();
    directory
        .create_organisation(&organisation, &someone())
        .await
        .unwrap();
    directory
        .create_repository(&organisation, &name)
        .await
        .unwrap();
    let deletion = Deletion {
        at: 0,
        by: someone(),
    };
    directory
        .delete_repository(&organisation, &name, &deletion)
        .await
        .unwrap();
    let due = DueBefore {
        deletion: 0,
        import_progress: 0,
        looked: 0,
    };

    directory.purge().claim(due, NOW, LEASE).await.unwrap();

    assert!(
        directory
            .undelete_repository(&organisation, &name, &deletion.by)
            .await
            .is_err()
    );
}

/// Tokio's clock, which a test with a paused one moves: `NOW` where the test starts.
struct Clock {
    started: tokio::time::Instant,
    /// How long both of its clocks stood still, as in a machine paused and resumed.
    stood_still: Mutex<Duration>,
}

#[cfg(test)]
impl Clock {
    fn new() -> Self {
        Self {
            started: tokio::time::Instant::now(),
            stood_still: Mutex::default(),
        }
    }

    /// Stops both clocks for `duration` while the time passes for everyone else.
    async fn stand_still(&self, duration: Duration) {
        *self
            .stood_still
            .lock()
            .unwrap_or_else(PoisonError::into_inner) += duration;
        tokio::time::advance(duration).await;
    }
}

impl BackgroundEnvironment for Clock {
    fn now(&self) -> i64 {
        NOW + i64::try_from(self.monotonic().as_secs()).unwrap_or(i64::MAX)
    }

    fn monotonic(&self) -> Duration {
        let stood_still = *self
            .stood_still
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.started.elapsed().saturating_sub(stood_still)
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send {
        tokio::time::sleep(duration)
    }

    fn log(&self, _: &str) {}
}

/// How the registry answers a purge.
#[derive(Clone, Copy)]
enum Answer {
    Removes,
    Fails,
    /// Removes whatever is there every [`STEP`], and never finishes.
    Endless,
}

/// The longest a removal of the test's registry takes.
const REMOVAL: Duration = Duration::from_secs(60);
const STEP: Duration = Duration::from_secs(10);

/// A registry holding images of `acme/api`, as one purger reaches it.
struct Registry {
    answer: Mutex<Answer>,
    images: Arc<Mutex<Vec<&'static str>>>,
    clock: Arc<Clock>,
    /// When a removal asked how long the name is held, and the answer.
    held: Mutex<Vec<(Duration, Duration)>>,
}

impl Registry {
    async fn remove(&self, held: &NameHeld<'_>) -> Result<(), RepositoryImagesError> {
        let left = held().await;
        let mut asked = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        asked.push((self.clock.monotonic(), left));
        if left <= REMOVAL {
            return Err(RepositoryImagesError::NotHeld);
        }
        let mut images = self.images.lock().unwrap_or_else(PoisonError::into_inner);
        images.clear();
        Ok(())
    }
}

#[async_trait::async_trait]
impl RepositoryImages for Registry {
    async fn purge_repository(
        &self,
        _: &OrganisationName,
        _: &RepositoryName,
        held: &NameHeld<'_>,
    ) -> Result<(), RepositoryImagesError> {
        let answer = *self.answer.lock().unwrap_or_else(PoisonError::into_inner);
        match answer {
            Answer::Removes => self.remove(held).await,
            Answer::Fails => Err(RepositoryImagesError::Backend("down".to_owned())),
            Answer::Endless => loop {
                self.remove(held).await?;
                tokio::time::sleep(STEP).await;
            },
        }
    }
}

/// The directory over a connection that can fall silent: a renewal then never answers.
struct Connection {
    directory: MemoryDirectoryPurge,
    silent: AtomicBool,
}

#[async_trait::async_trait]
impl DirectoryPurge for Connection {
    async fn claim(
        &self,
        due: DueBefore,
        now: i64,
        lease: i64,
    ) -> Result<Option<Claim>, DirectoryPurgeError> {
        self.directory.claim(due, now, lease).await
    }

    async fn renew(&self, claim: &Claim, lease: i64) -> Result<(), DirectoryPurgeError> {
        if self.silent.load(Ordering::Relaxed) {
            std::future::pending::<()>().await;
        }
        self.directory.renew(claim, lease).await
    }

    async fn remove_rows(
        &self,
        repository: RepositoryId,
        token: ClaimToken,
    ) -> Result<u64, DirectoryPurgeError> {
        self.directory.remove_rows(repository, token).await
    }

    async fn record_look(
        &self,
        repository: RepositoryId,
        token: ClaimToken,
        now: i64,
    ) -> Result<(), DirectoryPurgeError> {
        self.directory.record_look(repository, token, now).await
    }

    async fn remove_repository(
        &self,
        repository: RepositoryId,
        token: ClaimToken,
    ) -> Result<(), DirectoryPurgeError> {
        self.directory.remove_repository(repository, token).await
    }

    async fn remove_organisation(
        &self,
        organisation: &OrganisationName,
        token: ClaimToken,
    ) -> Result<(), DirectoryPurgeError> {
        self.directory
            .remove_organisation(organisation, token)
            .await
    }
}

/// How long the deployment's grants last.
const GRANT_EXPIRY: Duration = Duration::from_secs(900);

/// One process that purges.
#[cfg(test)]
struct Worker {
    registry: Arc<Registry>,
    connection: Arc<Connection>,
    purger: Purger<Clock>,
}

#[cfg(test)]
impl Worker {
    /// A pass, and where it was a repository's first look, the pass of its second once that is due.
    async fn purge(&self) -> Purged {
        match self.purger.pass().await {
            Purged::Looked => {
                tokio::time::advance(late_wait(GRANT_EXPIRY)).await;
                self.purger.pass().await
            }
            purged @ (Purged::Idle
            | Purged::Unavailable
            | Purged::Removed
            | Purged::Failed
            | Purged::Refused) => purged,
        }
    }
}

/// A deleted `acme/api` past its retention, its objects and its image `old`.
#[cfg(test)]
struct Deployment {
    directory: MemoryRepositoryDirectory,
    objects: Arc<MemoryObjectStore>,
    tarballs: Arc<MemoryPackageTarballs>,
    images: Arc<Mutex<Vec<&'static str>>>,
    clock: Arc<Clock>,
    repository: RepositoryId,
}

#[cfg(test)]
impl Deployment {
    async fn new() -> Self {
        let directory = MemoryRepositoryDirectory::default();
        let (organisation, name) = names();
        directory
            .create_organisation(&organisation, &someone())
            .await
            .unwrap();
        let created = directory.create_repository(&organisation, &name);
        let repository = created.await.unwrap();
        let deletion = Deletion {
            at: 0,
            by: someone(),
        };
        directory
            .delete_repository(&organisation, &name, &deletion)
            .await
            .unwrap();
        let objects = Arc::new(MemoryObjectStore::default());
        // Marked while it holds nothing, as by the first check of the installation's worker.
        let deployment = Ownership {
            installation: Arc::new(directory.installation()),
            marker: Arc::new(objects.marker()),
        };
        deployment.check().await.unwrap();
        Self {
            directory,
            objects,
            tarballs: Arc::new(MemoryPackageTarballs::default()),
            images: Arc::new(Mutex::new(vec!["old"])),
            clock: Arc::new(Clock::new()),
            repository,
        }
    }

    fn worker(&self, answer: Answer) -> Worker {
        self.worker_on(answer, self.clock.clone())
    }

    /// The directory's own clock: `NOW` where the test starts, moving with Tokio's clock however
    /// a worker's stands still.
    fn directory_clock(&self) -> DirectoryClock {
        let started = self.clock.started;
        Arc::new(move || NOW + i64::try_from(started.elapsed().as_secs()).unwrap_or(i64::MAX))
    }

    /// A worker whose clocks are `clock`.
    fn worker_on(&self, answer: Answer, clock: Arc<Clock>) -> Worker {
        let registry = Arc::new(Registry {
            answer: Mutex::new(answer),
            images: self.images.clone(),
            clock: clock.clone(),
            held: Mutex::default(),
        });
        let connection = Arc::new(Connection {
            directory: self.directory.purge().with_clock(self.directory_clock()),
            silent: AtomicBool::new(false),
        });
        Worker {
            purger: Purger {
                directory: connection.clone(),
                objects: self.objects.clone(),
                incoming: self.objects.clone(),
                ownership: Arc::new(self.ownership()),
                tarballs: self.tarballs.clone(),
                images: Some(registry.clone()),
                retention: Retention::new(0),
                abandoned_import: Duration::from_secs(1),
                grant_expiry: GRANT_EXPIRY,
                environment: clock,
            },
            registry,
            connection,
        }
    }

    /// Whether the store is this deployment's.
    fn ownership(&self) -> Ownership {
        Ownership {
            installation: Arc::new(self.directory.installation()),
            marker: Arc::new(self.objects.marker()),
        }
    }

    /// Creates a repository under the purged one's name and pushes the image `live` to it.
    async fn reuse_the_name(&self) {
        let (organisation, name) = names();
        let created = self.directory.create_repository(&organisation, &name);
        // The name's next repository is told apart from the purged one by its identifier, which
        // a job identity token's `sub` carries (ADR 0122).
        assert_ne!(created.await.unwrap(), self.repository);
        self.images.lock().unwrap().push("live");
    }

    fn images(&self) -> Vec<&'static str> {
        self.images.lock().unwrap().clone()
    }
}

#[tokio::test(start_paused = true)]
async fn a_purge_removes_the_repositorys_chunks_and_keeps_the_same_ones_of_another() {
    let deployment = Deployment::new().await;
    let purged = deployment.repository;
    let other = RepositoryId::new(purged.value() + 1);
    // A chunk, and the list naming it, stored by two repositories under the same addresses.
    let chunk = b"a chunk".to_vec();
    let list = Address::of(&chunk).to_string().into_bytes();
    let objects = &deployment.objects;
    for repository in [purged, other] {
        for bytes in [&chunk, &list] {
            objects.put(repository, bytes.clone()).await.unwrap();
        }
    }
    let worker = deployment.worker(Answer::Removes);

    assert_eq!(worker.purge().await, Purged::Removed);

    for bytes in [&chunk, &list] {
        let address = Address::of(bytes);
        assert!(!objects.exists(purged, address).await.unwrap());
        assert!(objects.exists(other, address).await.unwrap());
    }
    assert!(deployment.images().is_empty());
    assert_eq!(worker.purger.pass().await, Purged::Idle);
}

#[tokio::test(start_paused = true)]
async fn a_purge_removes_the_uploads_and_what_arrives_before_its_second_look_then_frees_the_name() {
    let deployment = Deployment::new().await;
    let purged = deployment.repository;
    let other = RepositoryId::new(purged.value() + 1);
    let objects = &deployment.objects;
    let (early, late) = (UploadId::from_bytes([1; 16]), UploadId::from_bytes([2; 16]));
    for repository in [purged, other] {
        objects.arrive(repository, early, b"early".to_vec());
    }
    let worker = deployment.worker(Answer::Removes);
    let (organisation, name) = names();

    assert_eq!(worker.purger.pass().await, Purged::Looked);
    assert!(objects.uploads(purged).is_empty());
    assert_eq!(objects.uploads(other), [early]);
    assert!(deployment.images().is_empty());
    let reused = deployment.directory.create_repository(&organisation, &name);
    assert!(reused.await.is_err());

    // Under a grant that still stood, and by a put that was under way, at the first look.
    objects.arrive(purged, late, b"late".to_vec());
    let put = objects.put(purged, b"late".to_vec()).await.unwrap();
    tokio::time::advance(late_wait(GRANT_EXPIRY) - Duration::from_secs(1)).await;
    assert_eq!(worker.purger.pass().await, Purged::Idle);
    assert_eq!(objects.uploads(purged), [late]);

    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(worker.purger.pass().await, Purged::Removed);
    assert!(objects.uploads(purged).is_empty());
    assert!(!objects.exists(purged, put).await.unwrap());
    assert_eq!(objects.uploads(other), [early]);
    deployment.reuse_the_name().await;
}

#[test]
fn the_second_look_waits_an_hour_or_a_grants_lifetime_whichever_is_longer() {
    let hour = Duration::from_secs(60 * 60);
    assert_eq!(late_wait(Duration::from_secs(900)), hour);
    assert_eq!(late_wait(2 * hour), 2 * hour);
}

/// The repository's objects and images are left where the store is not this installation's, and
/// nothing is claimed.
#[cfg(test)]
async fn a_purge_that_removes_nothing(deployment: &Deployment) {
    let purged = deployment.repository;
    let objects = &deployment.objects;
    let address = objects.put(purged, b"kept".to_vec()).await.unwrap();
    let worker = deployment.worker(Answer::Removes);

    assert_eq!(worker.purger.pass().await, Purged::Refused);

    assert!(objects.exists(purged, address).await.unwrap());
    assert_eq!(deployment.images(), ["old"]);
}

#[tokio::test(start_paused = true)]
async fn a_purge_in_a_store_another_installation_marked_removes_nothing() {
    let deployment = Deployment::new().await;
    // Another installation, with a database of its own, marked the store first.
    let marker = deployment.objects.marker();
    marker.erase();
    let another = Ownership {
        installation: Arc::new(MemoryRepositoryDirectory::default().installation()),
        marker: Arc::new(marker),
    };
    assert_eq!(another.claim().await, Ok(Claimed::Marked));

    a_purge_that_removes_nothing(&deployment).await;
}

#[tokio::test(start_paused = true)]
async fn a_purge_by_a_database_behind_the_stores_mark_removes_nothing() {
    let deployment = Deployment::new().await;
    let marker = deployment.objects.marker();
    let Marked::Present(mark, version) = marker.read().await.unwrap() else {
        panic!("the store is not marked");
    };
    // The mark of the same installation as raised before the database was restored.
    let raised = StoreMark {
        highest_repository: deployment.repository.value() + 5,
        ..mark
    };
    assert!(marker.replace(&raised, &version).await.unwrap());

    a_purge_that_removes_nothing(&deployment).await;
}

#[tokio::test(start_paused = true)]
async fn a_purge_in_a_store_whose_mark_cannot_be_read_removes_nothing() {
    let deployment = Deployment::new().await;
    deployment.objects.marker().scribble();

    a_purge_that_removes_nothing(&deployment).await;
}

#[tokio::test(start_paused = true)]
async fn a_purge_in_a_store_holding_objects_and_no_mark_removes_nothing_until_it_is_claimed() {
    let deployment = Deployment::new().await;
    deployment.objects.marker().erase();

    a_purge_that_removes_nothing(&deployment).await;

    // The operator's claim; the refused pass claimed nothing, so the next purges at once.
    assert_eq!(deployment.ownership().claim().await, Ok(Claimed::Marked));
    let worker = deployment.worker(Answer::Removes);
    assert_eq!(worker.purge().await, Purged::Removed);
    assert!(deployment.images().is_empty());
}

/// The stamp the store's mark holds now.
#[cfg(test)]
async fn stamp(deployment: &Deployment) -> Stamp {
    match deployment.objects.marker().read().await.unwrap() {
        Marked::Present(mark, _) => mark.stamp,
        other @ (Marked::Absent | Marked::Unreadable(_)) => panic!("not marked: {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn a_pass_with_nothing_due_still_writes_the_mark_again() {
    let deployment = Deployment::new().await;
    let worker = deployment.worker(Answer::Removes);
    assert_eq!(worker.purge().await, Purged::Removed);

    let before = stamp(&deployment).await;
    assert_eq!(worker.purger.pass().await, Purged::Idle);
    assert_ne!(stamp(&deployment).await, before);
}

#[tokio::test(start_paused = true)]
async fn a_database_restored_to_an_earlier_point_purges_nothing_until_it_takes_the_store_over() {
    let deployment = Deployment::new().await;
    // Backed up, then checked again by the worker before the database is restored.
    let installation = deployment.directory.installation();
    let backup = installation.snapshot();
    deployment.ownership().check().await.unwrap();
    installation.restore(&backup);

    a_purge_that_removes_nothing(&deployment).await;
    // Neither new repositories nor a lapsed lease let it through.
    let (organisation, _) = names();
    deployment
        .directory
        .create_repository(&organisation, &"web".parse().unwrap())
        .await
        .unwrap();
    tokio::time::advance(Duration::from_secs(600)).await;
    assert_eq!(
        deployment.worker(Answer::Removes).purger.pass().await,
        Purged::Refused
    );
    assert_eq!(deployment.images(), ["old"]);

    assert_eq!(
        deployment.ownership().take_over().await,
        Ok(Claimed::TakenOver)
    );
    assert_eq!(
        deployment.worker(Answer::Removes).purge().await,
        Purged::Removed
    );
    assert!(deployment.images().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_purge_removes_the_repositorys_tarballs_and_keeps_the_same_ones_of_another() {
    let deployment = Deployment::new().await;
    let purged = deployment.repository;
    let other = RepositoryId::new(purged.value() + 1);
    let tarballs = &deployment.tarballs;
    for bytes in [b"one".to_vec(), b"two".to_vec()] {
        let digest = TarballDigest::of(&bytes);
        for repository in [purged, other] {
            tarballs
                .put(repository, &digest, bytes.clone())
                .await
                .unwrap();
        }
    }
    let worker = deployment.worker(Answer::Removes);

    assert_eq!(worker.purge().await, Purged::Removed);

    assert_eq!(tarballs.count(purged), 0);
    assert_eq!(tarballs.count(other), 2);
    assert_eq!(
        tarballs
            .get(other, &TarballDigest::of(b"one"))
            .await
            .unwrap(),
        b"one"
    );
}

#[tokio::test(start_paused = true)]
async fn a_registry_that_fails_keeps_the_name_held_and_the_next_turn_frees_it() {
    let deployment = Deployment::new().await;
    let worker = deployment.worker(Answer::Fails);
    let (organisation, name) = names();
    let bytes = b"kept until the images are gone".to_vec();
    let objects = &deployment.objects;
    let address = objects.put(deployment.repository, bytes).await.unwrap();

    assert_eq!(worker.purger.pass().await, Purged::Failed);
    let created = deployment.directory.create_repository(&organisation, &name);
    assert!(created.await.is_err());
    let kept = objects.exists(deployment.repository, address).await;
    assert!(kept.unwrap());

    *worker.registry.answer.lock().unwrap() = Answer::Removes;
    assert_eq!(worker.purger.pass().await, Purged::Idle);
    tokio::time::advance(Duration::from_secs(300)).await;
    assert_eq!(worker.purge().await, Purged::Removed);
    deployment.reuse_the_name().await;
}

#[tokio::test(start_paused = true)]
async fn a_worker_stopped_past_its_lease_removes_no_image_of_the_names_next_repository() {
    let deployment = Deployment::new().await;
    let stopped = deployment.worker(Answer::Endless);
    let mut pass = pin!(stopped.purger.pass());
    // It is in the middle of the images, and then not run at all.
    let running = tokio::time::timeout(Duration::from_secs(15), pass.as_mut());
    assert!(running.await.is_err());
    tokio::time::advance(Duration::from_secs(300)).await;
    let next = deployment.worker(Answer::Removes);
    assert_eq!(next.purge().await, Purged::Removed);
    deployment.reuse_the_name().await;

    assert_eq!(pass.await, Purged::Failed);

    assert_eq!(deployment.images(), ["live"]);
}

#[tokio::test(start_paused = true)]
async fn a_worker_whose_clocks_stood_still_past_its_lease_removes_no_image_of_the_names_next_repository()
 {
    let deployment = Deployment::new().await;
    let clock = Arc::new(Clock::new());
    let paused = deployment.worker_on(Answer::Endless, clock.clone());
    let mut pass = pin!(paused.purger.pass());
    // It is in the middle of the images, and then its machine is paused: by its own clocks no time
    // passes, so its own deadline still holds when it runs again.
    let running = tokio::time::timeout(Duration::from_secs(15), pass.as_mut());
    assert!(running.await.is_err());
    clock.stand_still(Duration::from_secs(300)).await;
    let next = deployment.worker(Answer::Removes);
    assert_eq!(next.purge().await, Purged::Removed);
    deployment.reuse_the_name().await;

    assert_eq!(pass.await, Purged::Failed);

    assert_eq!(deployment.images(), ["live"]);
    let asked = paused.registry.held.lock().unwrap().clone();
    assert_eq!(asked.last().map(|(_, left)| *left), Some(Duration::ZERO));
}

#[tokio::test(start_paused = true)]
async fn a_renewal_holds_the_claim_by_the_directorys_clock_and_not_the_workers() {
    let deployment = Deployment::new().await;
    let due = DueBefore {
        deletion: 0,
        import_progress: 0,
        looked: 0,
    };
    let behind = deployment.worker(Answer::Removes);
    let claim = behind
        .connection
        .claim(due, NOW, LEASE)
        .await
        .unwrap()
        .unwrap();
    // The directory's clock moves on while the worker's own reads `NOW`, as one stood still.
    tokio::time::advance(Duration::from_secs(2 * LEASE.unsigned_abs())).await;

    behind.connection.renew(&claim, LEASE).await.unwrap();

    // The claim holds for a lease from the directory's time, so another worker cannot take it
    // while the one that renewed it believes it holds it.
    let other = deployment.worker(Answer::Removes);
    let taken = |now| other.connection.claim(due, now, LEASE);
    assert_eq!(taken(NOW + 3 * LEASE - 1).await.unwrap(), None);
    // The control: once that lease has passed, the claim is taken again.
    assert!(taken(NOW + 3 * LEASE).await.unwrap().is_some());
}

#[tokio::test(start_paused = true)]
async fn a_worker_does_not_renew_the_claim_another_took_after_it_lapsed() {
    let deployment = Deployment::new().await;
    let stopped = deployment.worker(Answer::Removes);
    let due = DueBefore {
        deletion: 0,
        import_progress: 0,
        looked: 0,
    };
    let claim = |now| stopped.connection.claim(due, now, LEASE);
    let earlier = claim(NOW).await.unwrap().unwrap();
    // The control: until it is taken again the claim is its holder's.
    let renewed = stopped.connection.renew(&earlier, LEASE).await;
    renewed.unwrap();
    let later = claim(NOW + LEASE).await.unwrap().unwrap();

    let renewed = stopped.connection.renew(&earlier, LEASE).await;

    assert_eq!(renewed, Err(DirectoryPurgeError::Lost));
    let removed = |token| {
        let connection = stopped.connection.clone();
        let repository = deployment.repository;
        async move { connection.remove_repository(repository, token).await }
    };
    assert_eq!(removed(earlier.token).await, Err(DirectoryPurgeError::Lost));
    assert_eq!(removed(later.token).await, Ok(()));
}

#[tokio::test(start_paused = true)]
async fn a_worker_whose_renewal_goes_unanswered_stops_before_its_lease_lapses() {
    let deployment = Deployment::new().await;
    let silent = deployment.worker(Answer::Endless);
    let mut pass = pin!(silent.purger.pass());
    let running = tokio::time::timeout(Duration::from_secs(5), pass.as_mut());
    assert!(running.await.is_err());
    silent.connection.silent.store(true, Ordering::Relaxed);
    let next = deployment.worker(Answer::Removes);
    let reuse = async {
        while next.purge().await != Purged::Removed {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        deployment.reuse_the_name().await;
        // Longer than any claim of the silent worker could last.
        tokio::time::sleep(Duration::from_secs(600)).await;
    };

    let (ended, ()) = tokio::join!(
        async {
            let ended = pass.await;
            (ended, deployment.clock.monotonic())
        },
        reuse
    );

    assert_eq!(ended.0, Purged::Failed);
    // The renewal asked for before the removal at 10 s is given up after 30 s, not left to the
    // lease, and the removal is not sent.
    assert!(ended.1 < Duration::from_secs(45), "{:?}", ended.1);
    assert_eq!(deployment.images(), ["live"]);
    let asked = silent.registry.held.lock().unwrap().clone();
    assert_eq!(asked.last().map(|(_, left)| *left), Some(Duration::ZERO));
    for (at, left) in asked {
        assert!(at + left < Duration::from_secs(300), "{left:?} at {at:?}");
    }
}
