//! Whether the object store is the installation's own (issue #468), against the in-memory
//! directory and store.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use adapter_memory::{MemoryObjectStore, MemoryRepositoryDirectory, MemoryStoreMarker};
use app::domain::tenancy::name::{OrganisationName, RepositoryName};
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::source::object_store::ObjectStore;
use app::port::driven::tenancy::ownership::{
    MarkVersion, Marked, OwnershipError, StoreMark, StoreMarker,
};
use app::port::driven::tenancy::repository_directory::RepositoryDirectory;
use app::use_case::tenancy::ownership::{Claimed, NotOwned, Ownership};
use metrics_exporter_prometheus::PrometheusBuilder;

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
    directory.create_organisation(&organisation).await.unwrap();
    directory
        .create_repository(&organisation, &name)
        .await
        .unwrap()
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

    let second = create(&directory, "globex").await;
    objects.put(second, b"bytes".to_vec()).await.unwrap();
    assert_eq!(ownership.check().await, Ok(()));
    assert_eq!(
        mark(&objects).await,
        StoreMark {
            highest_repository: second.value(),
            ..marked
        }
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
    // The operator's claim does not take it either.
    assert!(installation(&other, &objects).claim().await.is_err());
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
