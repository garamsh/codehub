//! Whether the object store is the installation's own (issue #468), against the in-memory
//! directory and store.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adapter_memory::{
    MemoryInstallation, MemoryObjectStore, MemoryRepositoryDirectory, MemoryStoreMarker,
};
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::organisation::ownership::{
    Installation, InstallationCheck, MarkVersion, Marked, OwnershipError, Recorded, Stamp,
    StoreMark, StoreMarker,
};
use app::port::driven::organisation::repository_directory::RepositoryDirectory;
use app::port::driven::store::object_store::ObjectStore;
use app::use_case::organisation::ownership::{Claimed, NotOwned, Ownership};
use metrics_exporter_prometheus::PrometheusBuilder;
use test_support::contract::someone;

/// One installation's directory over `objects`.
#[cfg(test)]
fn installation(directory: &MemoryRepositoryDirectory, objects: &MemoryObjectStore) -> Ownership {
    Ownership {
        installation: Arc::new(directory.installation()),
        marker: Arc::new(objects.marker()),
    }
}

#[cfg(test)]
async fn create(directory: &MemoryRepositoryDirectory, organisation: &str) -> RepositoryId {
    let organisation: OrganisationName = organisation.parse().unwrap();
    let name: RepositoryName = "app".parse().unwrap();
    directory
        .create_organisation(&organisation, &someone())
        .await
        .unwrap();
    directory
        .create_repository(&organisation, &name)
        .await
        .unwrap()
}

#[cfg(test)]
async fn recorded(directory: &MemoryRepositoryDirectory) -> Recorded {
    let installation = directory.installation();
    let mut check = installation.begin().await.unwrap();
    check.recorded().await.unwrap()
}

#[cfg(test)]
async fn mark(objects: &MemoryObjectStore) -> StoreMark {
    match objects.marker().read().await.unwrap() {
        Marked::Present(mark, _) => mark,
        other @ (Marked::Absent | Marked::Unreadable(_)) => panic!("not marked: {other:?}"),
    }
}

#[tokio::test]
async fn marks_a_store_holding_nothing_and_raises_the_mark_with_the_database() {
    let (directory, objects) = (
        MemoryRepositoryDirectory::default(),
        MemoryObjectStore::default(),
    );
    let ownership = installation(&directory, &objects);
    let first = create(&directory, "acme").await;

    assert_eq!(ownership.check().await, Ok(()));
    let marked = mark(&objects).await;
    assert_eq!(marked.highest_repository, first.value());
    assert_eq!(recorded(&directory).await.stamp, Some(marked.stamp));

    let second = create(&directory, "globex").await;
    objects.put(second, b"bytes".to_vec()).await.unwrap();
    assert_eq!(ownership.check().await, Ok(()));
    let raised = mark(&objects).await;
    assert_eq!(raised.highest_repository, second.value());
    assert_eq!(raised.installation, marked.installation);
    // Each check writes a stamp of its own, which the database records as the mark's.
    assert_ne!(raised.stamp, marked.stamp);
    let recorded = recorded(&directory).await;
    assert_eq!(
        (recorded.stamp, recorded.next),
        (Some(raised.stamp), Some(raised.stamp))
    );
}

#[tokio::test]
async fn refuses_a_store_another_installation_marked() {
    let objects = MemoryObjectStore::default();
    let (one, other) = (
        MemoryRepositoryDirectory::default(),
        MemoryRepositoryDirectory::default(),
    );
    assert_eq!(installation(&one, &objects).check().await, Ok(()));
    let first = mark(&objects).await;

    let refused = installation(&other, &objects).check().await;

    assert_eq!(
        refused,
        Err(NotOwned::Another {
            installation: first.installation.clone()
        })
    );
    // The operator's claim does not take it either, nor does taking it over.
    assert!(installation(&other, &objects).claim().await.is_err());
    assert!(installation(&other, &objects).take_over().await.is_err());
    assert_eq!(mark(&objects).await, first);
}

#[tokio::test]
async fn refuses_a_store_holding_objects_and_no_mark_until_an_operator_claims_it() {
    let (directory, objects) = (
        MemoryRepositoryDirectory::default(),
        MemoryObjectStore::default(),
    );
    let repository = create(&directory, "acme").await;
    objects.put(repository, b"bytes".to_vec()).await.unwrap();
    let ownership = installation(&directory, &objects);

    assert_eq!(ownership.check().await, Err(NotOwned::Unmarked));
    assert_eq!(objects.marker().read().await.unwrap(), Marked::Absent);

    assert_eq!(ownership.claim().await, Ok(Claimed::Marked));
    assert_eq!(ownership.check().await, Ok(()));
    assert_eq!(ownership.claim().await, Ok(Claimed::Already));
}

#[tokio::test]
async fn refuses_a_mark_that_cannot_be_read_and_leaves_it() {
    let (directory, objects) = (
        MemoryRepositoryDirectory::default(),
        MemoryObjectStore::default(),
    );
    objects.marker().scribble();
    let ownership = installation(&directory, &objects);

    assert!(matches!(
        ownership.check().await,
        Err(NotOwned::Unreadable(_))
    ));
    assert!(matches!(
        ownership.claim().await,
        Err(NotOwned::Unreadable(_))
    ));
    assert!(matches!(
        ownership.take_over().await,
        Err(NotOwned::Unreadable(_))
    ));
    assert!(matches!(
        objects.marker().read().await.unwrap(),
        Marked::Unreadable(_)
    ));
}

#[tokio::test]
async fn refuses_a_database_behind_the_mark_and_counts_the_refusal() {
    let recorder = PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    let _installed = metrics::set_default_local_recorder(&recorder);
    let (directory, objects) = (
        MemoryRepositoryDirectory::default(),
        MemoryObjectStore::default(),
    );
    let repository = create(&directory, "acme").await;
    let ownership = installation(&directory, &objects);
    assert_eq!(ownership.check().await, Ok(()));
    // The mark as raised before the database was restored to an earlier point.
    let marker = objects.marker();
    let Marked::Present(marked, version) = marker.read().await.unwrap() else {
        panic!("not marked");
    };
    let ahead = StoreMark {
        highest_repository: repository.value() + 3,
        ..marked
    };
    assert!(marker.replace(&ahead, &version).await.unwrap());

    assert_eq!(
        ownership.check().await,
        Err(NotOwned::Behind {
            database: repository.value(),
            mark: repository.value() + 3,
        })
    );
    assert!(ownership.claim().await.is_err());
    assert_eq!(mark(&objects).await, ahead);
    let text = handle.render();
    assert!(
        text.contains(r#"codehub_object_store_refusals_total{reason="database_behind"} 1"#),
        "{text}"
    );

    // Taken over, the database numbers its next repositories past the mark's.
    assert_eq!(ownership.take_over().await, Ok(Claimed::TakenOver));
    assert_eq!(ownership.check().await, Ok(()));
    assert!(create(&directory, "globex").await.value() > repository.value() + 3);
}

/// A marker over which another process writes the mark once, just before the first replace.
#[cfg(test)]
struct Racing {
    inner: MemoryStoreMarker,
    raced: AtomicBool,
}

#[cfg(test)]
#[async_trait::async_trait]
impl StoreMarker for Racing {
    async fn read(&self) -> Result<Marked, OwnershipError> {
        self.inner.read().await
    }

    async fn create(&self, mark: &StoreMark) -> Result<bool, OwnershipError> {
        self.inner.create(mark).await
    }

    async fn replace(
        &self,
        mark: &StoreMark,
        version: &MarkVersion,
    ) -> Result<bool, OwnershipError> {
        if !self.raced.swap(true, Ordering::SeqCst) {
            let Marked::Present(held, current) = self.inner.read().await? else {
                return Err(OwnershipError("the store is not marked".to_owned()));
            };
            if !self.inner.replace(&held, &current).await? {
                return Err(OwnershipError("the race was lost".to_owned()));
            }
        }
        self.inner.replace(mark, version).await
    }

    async fn holds_objects(&self) -> Result<bool, OwnershipError> {
        self.inner.holds_objects().await
    }
}

#[tokio::test]
async fn reads_the_mark_again_where_another_wrote_it_since() {
    let (directory, objects) = (
        MemoryRepositoryDirectory::default(),
        MemoryObjectStore::default(),
    );
    assert_eq!(installation(&directory, &objects).check().await, Ok(()));
    let repository = create(&directory, "acme").await;
    let ownership = Ownership {
        installation: Arc::new(directory.installation()),
        marker: Arc::new(Racing {
            inner: objects.marker(),
            raced: AtomicBool::new(false),
        }),
    };

    assert_eq!(ownership.check().await, Ok(()));

    assert_eq!(mark(&objects).await.highest_repository, repository.value());
}

#[tokio::test]
async fn refuses_a_database_restored_to_an_earlier_point_until_it_takes_the_store_over() {
    let recorder = PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    let _installed = metrics::set_default_local_recorder(&recorder);
    let (directory, objects) = (
        MemoryRepositoryDirectory::default(),
        MemoryObjectStore::default(),
    );
    let repository = create(&directory, "acme").await;
    let ownership = installation(&directory, &objects);
    assert_eq!(ownership.check().await, Ok(()));
    let backup = directory.installation().snapshot();
    // Checked again once the backup is taken: the mark holds a stamp the backup does not.
    assert_eq!(ownership.check().await, Ok(()));
    directory.installation().restore(&backup);

    // As many repository ids as the mark records; the stamp alone tells.
    assert_eq!(
        recorded(&directory).await.highest_repository,
        repository.value()
    );
    assert_eq!(ownership.check().await, Err(NotOwned::Stamp));
    // It stays refused, whatever the database does next.
    create(&directory, "globex").await;
    create(&directory, "initech").await;
    assert_eq!(ownership.check().await, Err(NotOwned::Stamp));
    assert_eq!(ownership.claim().await, Err(NotOwned::Stamp));
    let text = handle.render();
    assert!(
        text.contains(r#"codehub_object_store_refusals_total{reason="stamp"} 2"#),
        "{text}"
    );

    let refused = mark(&objects).await;
    assert_eq!(ownership.take_over().await, Ok(Claimed::TakenOver));
    let taken = mark(&objects).await;
    assert_ne!(taken.stamp, refused.stamp);
    assert_eq!(ownership.check().await, Ok(()));
    assert!(create(&directory, "hooli").await.value() > refused.highest_repository);
    // A take-over of a store the database agrees with takes nothing over.
    assert_eq!(ownership.take_over().await, Ok(Claimed::Already));
}

#[tokio::test]
async fn two_databases_with_one_installations_value_on_one_store_refuse_whichever_checked_first() {
    let objects = MemoryObjectStore::default();
    let (production, copy) = (
        MemoryRepositoryDirectory::default(),
        MemoryRepositoryDirectory::default(),
    );
    create(&production, "acme").await;
    assert_eq!(installation(&production, &objects).check().await, Ok(()));
    // A copy of the database, pointed at the same store.
    copy.installation()
        .restore(&production.installation().snapshot());

    assert_eq!(installation(&copy, &objects).check().await, Ok(()));
    assert_eq!(
        installation(&production, &objects).check().await,
        Err(NotOwned::Stamp)
    );
    assert_eq!(installation(&copy, &objects).check().await, Ok(()));

    // Once the copy is stopped, production takes the store over, and the copy is refused.
    assert_eq!(
        installation(&production, &objects).take_over().await,
        Ok(Claimed::TakenOver)
    );
    assert_eq!(installation(&production, &objects).check().await, Ok(()));
    assert_eq!(
        installation(&copy, &objects).check().await,
        Err(NotOwned::Stamp)
    );
}

/// The installation of a directory, whose checks are cut short as a process killed is: the next
/// settle fails while `cut` is set, and is not made.
#[cfg(test)]
struct Cut {
    inner: MemoryInstallation,
    cut: Arc<AtomicBool>,
}

#[cfg(test)]
struct CutCheck {
    inner: Box<dyn InstallationCheck>,
    cut: Arc<AtomicBool>,
}

#[cfg(test)]
#[async_trait::async_trait]
impl Installation for Cut {
    async fn begin(&self) -> Result<Box<dyn InstallationCheck>, OwnershipError> {
        Ok(Box::new(CutCheck {
            inner: self.inner.begin().await?,
            cut: Arc::clone(&self.cut),
        }))
    }
}

#[cfg(test)]
#[async_trait::async_trait]
impl InstallationCheck for CutCheck {
    async fn recorded(&mut self) -> Result<Recorded, OwnershipError> {
        self.inner.recorded().await
    }

    async fn propose(&mut self, read: Option<Stamp>, next: Stamp) -> Result<bool, OwnershipError> {
        self.inner.propose(read, next).await
    }

    async fn settle(&mut self, stamp: Stamp) -> Result<(), OwnershipError> {
        if self.cut.swap(false, Ordering::SeqCst) {
            return Err(OwnershipError("cut short".to_owned()));
        }
        self.inner.settle(stamp).await
    }

    async fn skip_repositories(&mut self, highest: u64) -> Result<(), OwnershipError> {
        self.inner.skip_repositories(highest).await
    }
}

/// A marker whose next replace fails while `cut` is set, and is not made.
#[cfg(test)]
struct Unwritten {
    inner: MemoryStoreMarker,
    cut: Arc<AtomicBool>,
}

#[cfg(test)]
#[async_trait::async_trait]
impl StoreMarker for Unwritten {
    async fn read(&self) -> Result<Marked, OwnershipError> {
        self.inner.read().await
    }

    async fn create(&self, mark: &StoreMark) -> Result<bool, OwnershipError> {
        self.inner.create(mark).await
    }

    async fn replace(
        &self,
        mark: &StoreMark,
        version: &MarkVersion,
    ) -> Result<bool, OwnershipError> {
        if self.cut.swap(false, Ordering::SeqCst) {
            return Err(OwnershipError("cut short".to_owned()));
        }
        self.inner.replace(mark, version).await
    }

    async fn holds_objects(&self) -> Result<bool, OwnershipError> {
        self.inner.holds_objects().await
    }
}

#[tokio::test]
async fn a_check_cut_short_after_either_write_is_followed_by_one_that_passes() {
    let (directory, objects) = (
        MemoryRepositoryDirectory::default(),
        MemoryObjectStore::default(),
    );
    let (unsettled, unwritten) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let ownership = Ownership {
        installation: Arc::new(Cut {
            inner: directory.installation(),
            cut: Arc::clone(&unsettled),
        }),
        marker: Arc::new(Unwritten {
            inner: objects.marker(),
            cut: Arc::clone(&unwritten),
        }),
    };
    assert_eq!(ownership.check().await, Ok(()));

    // Cut after the database records the next stamp, before the mark holds it.
    unwritten.store(true, Ordering::SeqCst);
    assert!(matches!(
        ownership.check().await,
        Err(NotOwned::Unavailable(_))
    ));
    assert_eq!(ownership.check().await, Ok(()));

    // Cut after the mark holds it, before the database records it as the mark's.
    unsettled.store(true, Ordering::SeqCst);
    assert!(matches!(
        ownership.check().await,
        Err(NotOwned::Unavailable(_))
    ));
    let written = recorded(&directory).await;
    assert_ne!(written.stamp, written.next);
    assert_eq!(written.next, Some(mark(&objects).await.stamp));
    // And once more before the mark holds the stamp of the check after: the stamp the mark holds
    // is not lost by that check's proposing another.
    unwritten.store(true, Ordering::SeqCst);
    assert!(matches!(
        ownership.check().await,
        Err(NotOwned::Unavailable(_))
    ));
    assert_eq!(ownership.check().await, Ok(()));
    assert_eq!(ownership.check().await, Ok(()));
    let settled = recorded(&directory).await;
    assert_eq!(settled.stamp, Some(mark(&objects).await.stamp));
}

/// A marker that waits a moment before each write, so that checks running beside one another
/// would interleave there.
#[cfg(test)]
struct Slow {
    inner: MemoryStoreMarker,
}

#[cfg(test)]
#[async_trait::async_trait]
impl StoreMarker for Slow {
    async fn read(&self) -> Result<Marked, OwnershipError> {
        let read = self.inner.read().await;
        tokio::time::sleep(Duration::from_millis(1)).await;
        read
    }

    async fn create(&self, mark: &StoreMark) -> Result<bool, OwnershipError> {
        tokio::time::sleep(Duration::from_millis(1)).await;
        self.inner.create(mark).await
    }

    async fn replace(
        &self,
        mark: &StoreMark,
        version: &MarkVersion,
    ) -> Result<bool, OwnershipError> {
        tokio::time::sleep(Duration::from_millis(1)).await;
        self.inner.replace(mark, version).await
    }

    async fn holds_objects(&self) -> Result<bool, OwnershipError> {
        self.inner.holds_objects().await
    }
}

#[tokio::test(start_paused = true)]
async fn checks_of_one_installation_beside_one_another_lose_no_stamp_the_mark_holds() {
    let (directory, objects) = (
        MemoryRepositoryDirectory::default(),
        MemoryObjectStore::default(),
    );
    let worker = || Ownership {
        installation: Arc::new(directory.installation()),
        marker: Arc::new(Slow {
            inner: objects.marker(),
        }),
    };
    assert_eq!(worker().check().await, Ok(()));
    let (one, two, three) = (worker(), worker(), worker());

    let (first, second, third) = tokio::join!(one.check(), two.check(), three.check());

    assert_eq!((first, second, third), (Ok(()), Ok(()), Ok(())));
    assert_eq!(worker().check().await, Ok(()));
    assert_eq!(
        recorded(&directory).await.stamp,
        Some(mark(&objects).await.stamp)
    );
}

#[tokio::test]
async fn marks_a_store_as_it_starts_only_where_it_holds_nothing() {
    let (directory, objects) = (
        MemoryRepositoryDirectory::default(),
        MemoryObjectStore::default(),
    );
    let ownership = installation(&directory, &objects);
    let repository = create(&directory, "acme").await;

    assert_eq!(ownership.mark_if_empty().await, Ok(true));
    let marked = mark(&objects).await;
    assert_eq!(recorded(&directory).await.stamp, Some(marked.stamp));
    // A store already marked is left as it is.
    assert_eq!(ownership.mark_if_empty().await, Ok(false));
    assert_eq!(mark(&objects).await, marked);

    // So is one that holds objects and no mark.
    objects.marker().erase();
    objects.put(repository, b"bytes".to_vec()).await.unwrap();
    assert_eq!(ownership.mark_if_empty().await, Ok(false));
    assert_eq!(objects.marker().read().await.unwrap(), Marked::Absent);
}

/// A write of the mark that a check made, whose answer was an error, held back until the next.
#[cfg(test)]
enum Held {
    Create(StoreMark),
    Replace(StoreMark, MarkVersion),
}

/// A marker whose first write answers with an error while the store goes on to make it, just
/// before the next write: as a write that timed out and was still on its way.
#[cfg(test)]
struct Late {
    inner: MemoryStoreMarker,
    first: AtomicBool,
    held: Mutex<Option<Held>>,
}

#[cfg(test)]
impl Late {
    fn new(inner: MemoryStoreMarker) -> Self {
        Self {
            inner,
            first: AtomicBool::new(true),
            held: Mutex::new(None),
        }
    }

    /// Holds `write` back where it is the first, answering with the error its check sees, and
    /// otherwise makes the write held back first.
    async fn arrive(&self, write: Held) -> Result<(), OwnershipError> {
        if self.first.swap(false, Ordering::SeqCst) {
            *self.held.lock().unwrap() = Some(write);
            return Err(OwnershipError("timed out".to_owned()));
        }
        let held = self.held.lock().unwrap().take();
        match held {
            Some(Held::Create(mark)) => assert!(self.inner.create(&mark).await?),
            Some(Held::Replace(mark, version)) => {
                assert!(self.inner.replace(&mark, &version).await?);
            }
            None => {}
        }
        Ok(())
    }
}

#[cfg(test)]
#[async_trait::async_trait]
impl StoreMarker for Late {
    async fn read(&self) -> Result<Marked, OwnershipError> {
        self.inner.read().await
    }

    async fn create(&self, mark: &StoreMark) -> Result<bool, OwnershipError> {
        self.arrive(Held::Create(mark.clone())).await?;
        self.inner.create(mark).await
    }

    async fn replace(
        &self,
        mark: &StoreMark,
        version: &MarkVersion,
    ) -> Result<bool, OwnershipError> {
        self.arrive(Held::Replace(mark.clone(), version.clone()))
            .await?;
        self.inner.replace(mark, version).await
    }

    async fn holds_objects(&self) -> Result<bool, OwnershipError> {
        self.inner.holds_objects().await
    }
}

#[tokio::test]
async fn a_write_of_the_mark_arriving_after_its_check_failed_leaves_the_checks_after_passing() {
    let (directory, objects) = (
        MemoryRepositoryDirectory::default(),
        MemoryObjectStore::default(),
    );
    assert_eq!(installation(&directory, &objects).check().await, Ok(()));
    let ownership = Ownership {
        installation: Arc::new(directory.installation()),
        marker: Arc::new(Late::new(objects.marker())),
    };

    assert!(matches!(
        ownership.check().await,
        Err(NotOwned::Unavailable(_))
    ));
    // The next writes the same stamp again, so that the late write is the stamp it records.
    for _ in 0..3 {
        assert_eq!(ownership.check().await, Ok(()));
    }
    assert_eq!(
        recorded(&directory).await.stamp,
        Some(mark(&objects).await.stamp)
    );
}

#[tokio::test]
async fn a_first_mark_arriving_after_its_check_failed_leaves_the_checks_after_passing() {
    let (directory, objects) = (
        MemoryRepositoryDirectory::default(),
        MemoryObjectStore::default(),
    );
    let ownership = Ownership {
        installation: Arc::new(directory.installation()),
        marker: Arc::new(Late::new(objects.marker())),
    };

    assert!(matches!(
        ownership.check().await,
        Err(NotOwned::Unavailable(_))
    ));
    for _ in 0..3 {
        assert_eq!(ownership.check().await, Ok(()));
    }
    assert_eq!(
        recorded(&directory).await.stamp,
        Some(mark(&objects).await.stamp)
    );
}

#[tokio::test]
async fn a_check_records_no_stamp_over_one_another_proposed_since_it_read() {
    let directory = MemoryRepositoryDirectory::default();
    let installation = directory.installation();
    let mut check = installation.begin().await.unwrap();
    assert_eq!(check.propose(None, Stamp(1)).await, Ok(true));

    // Read before another proposed 1.
    assert_eq!(check.propose(None, Stamp(2)).await, Ok(false));
    assert_eq!(check.recorded().await.unwrap().next, Some(Stamp(1)));
    // The control: read after.
    assert_eq!(check.propose(Some(Stamp(1)), Stamp(2)).await, Ok(true));
    assert_eq!(check.recorded().await.unwrap().next, Some(Stamp(2)));
}
