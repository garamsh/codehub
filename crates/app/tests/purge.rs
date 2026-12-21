//! What a purge may claim, what a claim ends and what a pass removes, through the in-memory
//! adapters.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use adapter_memory::{MemoryObjectStore, MemoryRepositoryDirectory};
use app::domain::address::Address;
use app::domain::deletion::{Deletion, Retention};
use app::domain::name::{OrganisationName, RepositoryName};
use app::domain::principal::PrincipalId;
use app::domain::repository::RepositoryId;
use app::port::driven::directory_purge::{Condemned, DirectoryPurge, DueBefore};
use app::port::driven::object_store::ObjectStore;
use app::port::driven::repository_directory::RepositoryDirectory;
use app::port::driven::repository_images::{RepositoryImages, RepositoryImagesError};
use app::use_case::environment::BackgroundEnvironment;
use app::use_case::purge::{Purged, Purger};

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
    directory.create_organisation(&organisation).await.unwrap();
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
    };

    let claimed = directory.purge().claim(due, NOW, LEASE).await.unwrap();

    assert_eq!(
        claimed,
        Some(Condemned::Repository {
            repository: id,
            organisation,
            name,
        })
    );
    assert!(directory.record_import_progress(id).await.is_err());
    assert!(directory.reveal_repository(id).await.is_err());
}

#[tokio::test]
async fn a_claimed_deletion_cannot_be_undeleted() {
    let directory = MemoryRepositoryDirectory::default();
    let (organisation, name) = names();
    directory.create_organisation(&organisation).await.unwrap();
    directory
        .create_repository(&organisation, &name)
        .await
        .unwrap();
    let deletion = Deletion {
        at: 0,
        by: PrincipalId::new_v7(1, [1; 10]),
    };
    directory
        .delete_repository(&organisation, &name, &deletion)
        .await
        .unwrap();
    let due = DueBefore {
        deletion: 0,
        import_progress: 0,
    };

    directory.purge().claim(due, NOW, LEASE).await.unwrap();

    assert!(
        directory
            .undelete_repository(&organisation, &name)
            .await
            .is_err()
    );
}

/// A clock the test sets, whose waits last a millisecond.
#[derive(Default)]
struct Clock(AtomicI64);

impl BackgroundEnvironment for Clock {
    fn now(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }

    async fn sleep(&self, _: Duration) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    fn log(&self, _: &str) {}
}

/// How the registry answers a purge.
#[derive(Clone, Copy)]
enum Answer {
    Removes,
    Fails,
    /// Answers after another purge of the same repository has finished.
    Outlasted,
}

struct Registry {
    answer: Mutex<Answer>,
    purged: Mutex<Vec<String>>,
    directory: Arc<MemoryRepositoryDirectory>,
    repository: RepositoryId,
}

#[async_trait::async_trait]
impl RepositoryImages for Registry {
    async fn purge_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<(), RepositoryImagesError> {
        let answer = *self.answer.lock().unwrap_or_else(PoisonError::into_inner);
        match answer {
            Answer::Removes => {}
            Answer::Fails => return Err(RepositoryImagesError::Backend("down".to_owned())),
            Answer::Outlasted => {
                let other = self.directory.purge();
                other
                    .remove_repository(self.repository)
                    .await
                    .map_err(|error| RepositoryImagesError::Backend(error.to_string()))?;
                std::future::pending::<()>().await;
            }
        }
        let mut purged = self.purged.lock().unwrap_or_else(PoisonError::into_inner);
        purged.push(format!("{organisation}/{repository}"));
        Ok(())
    }
}

/// A deleted `acme/api` past its retention, its objects, and the purger over them.
#[cfg(test)]
struct Purge {
    directory: Arc<MemoryRepositoryDirectory>,
    objects: Arc<MemoryObjectStore>,
    registry: Arc<Registry>,
    clock: Arc<Clock>,
    purger: Purger<Clock>,
    repository: RepositoryId,
}

#[cfg(test)]
async fn deleted_repository(answer: Answer) -> Purge {
    let directory = Arc::new(MemoryRepositoryDirectory::default());
    let (organisation, name) = names();
    directory.create_organisation(&organisation).await.unwrap();
    let repository = directory
        .create_repository(&organisation, &name)
        .await
        .unwrap();
    let deletion = Deletion {
        at: 0,
        by: PrincipalId::new_v7(1, [1; 10]),
    };
    directory
        .delete_repository(&organisation, &name, &deletion)
        .await
        .unwrap();
    let objects = Arc::new(MemoryObjectStore::default());
    let registry = Arc::new(Registry {
        answer: Mutex::new(answer),
        purged: Mutex::default(),
        directory: directory.clone(),
        repository,
    });
    let clock = Arc::new(Clock::default());
    clock.0.store(NOW, Ordering::Relaxed);
    let purger = Purger {
        directory: Arc::new(directory.purge()),
        objects: objects.clone(),
        images: Some(registry.clone()),
        retention: Retention::new(0),
        abandoned_import: Duration::from_secs(1),
        environment: clock.clone(),
    };
    Purge {
        directory,
        objects,
        registry,
        clock,
        purger,
        repository,
    }
}

#[tokio::test]
async fn a_purge_removes_the_repositorys_chunks_and_keeps_the_same_ones_of_another() {
    let purge = deleted_repository(Answer::Removes).await;
    let other = RepositoryId::new(purge.repository.value() + 1);
    // A chunk, and the list naming it, stored by two repositories under the same addresses.
    let chunk = b"a chunk".to_vec();
    let list = Address::of(&chunk).to_string().into_bytes();
    for repository in [purge.repository, other] {
        for bytes in [&chunk, &list] {
            purge.objects.put(repository, bytes.clone()).await.unwrap();
        }
    }

    assert_eq!(purge.purger.pass().await, Purged::Removed);

    for bytes in [&chunk, &list] {
        let address = Address::of(bytes);
        let held = |repository| purge.objects.exists(repository, address);
        assert!(!held(purge.repository).await.unwrap());
        assert!(held(other).await.unwrap());
    }
    assert_eq!(*purge.registry.purged.lock().unwrap(), ["acme/api"]);
    assert_eq!(purge.purger.pass().await, Purged::Idle);
}

#[tokio::test]
async fn a_registry_that_fails_keeps_the_name_held_and_the_next_turn_frees_it() {
    let purge = deleted_repository(Answer::Fails).await;
    let (organisation, name) = names();
    let bytes = b"kept until the images are gone".to_vec();
    let address = purge.objects.put(purge.repository, bytes).await.unwrap();

    assert_eq!(purge.purger.pass().await, Purged::Failed);
    let create = || purge.directory.create_repository(&organisation, &name);
    assert!(create().await.is_err());
    let held = purge.objects.exists(purge.repository, address).await;
    assert!(held.unwrap());

    *purge.registry.answer.lock().unwrap() = Answer::Removes;
    assert_eq!(purge.purger.pass().await, Purged::Idle);
    purge.clock.0.store(NOW + LEASE, Ordering::Relaxed);
    assert_eq!(purge.purger.pass().await, Purged::Removed);
    create().await.unwrap();
}

#[tokio::test]
async fn an_image_removal_stops_once_another_purge_has_freed_the_name() {
    let purge = deleted_repository(Answer::Outlasted).await;

    assert_eq!(purge.purger.pass().await, Purged::Failed);

    assert!(purge.registry.purged.lock().unwrap().is_empty());
}
