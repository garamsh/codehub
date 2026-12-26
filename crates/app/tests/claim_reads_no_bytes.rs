//! A claim learns each file's size and address without reading any blob's bytes.

#[cfg(test)]
pub mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use adapter_memory::MemoryObjectStore;
use app::domain::source::address::Address;
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::checks::check_definitions::CheckDefinitions;
use app::port::driven::source::object_store::{
    Grant, Holder, ObjectStore, ObjectStoreError, Written,
};
use app::port::driving::checks::jobs::Jobs;
use app::use_case::checks::jobs::{JobsAdapters, JobsService};
use app::use_case::checks::post_land_checks::{PostLandChecks, PostLandChecksAdapters};
use app::use_case::source::landing_attempts::LandingAttempts;
use common::Harness;
use test_support::contract::Deployment;
use test_support::contract::runner_deployment::{
    RunnerDeployment, check, definitions, land, organisation, runner, text,
};

/// An object store that answers as the memory store does and counts the reads of bytes.
struct CountingObjects {
    inner: Arc<MemoryObjectStore>,
    gets: AtomicU32,
}

#[async_trait::async_trait]
impl ObjectStore for CountingObjects {
    async fn written(
        &self,
        repository: RepositoryId,
        after: Option<Address>,
        limit: usize,
    ) -> Result<Vec<Written>, ObjectStoreError> {
        self.inner.written(repository, after, limit).await
    }

    async fn remove(
        &self,
        repository: RepositoryId,
        addresses: &[Address],
    ) -> Result<(), ObjectStoreError> {
        self.inner.remove(repository, addresses).await
    }

    async fn put(
        &self,
        repository: RepositoryId,
        bytes: Vec<u8>,
    ) -> Result<Address, ObjectStoreError> {
        self.inner.put(repository, bytes).await
    }

    async fn get(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<Vec<u8>, ObjectStoreError> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        self.inner.get(repository, address).await
    }

    async fn size(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<u64, ObjectStoreError> {
        self.inner.size(repository, address).await
    }

    async fn exists(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<bool, ObjectStoreError> {
        self.inner.exists(repository, address).await
    }

    async fn upload_grant(
        &self,
        repository: RepositoryId,
        address: Address,
        size: u64,
        holder: Holder,
    ) -> Result<Grant, ObjectStoreError> {
        self.inner
            .upload_grant(repository, address, size, holder)
            .await
    }

    async fn download_grant(
        &self,
        repository: RepositoryId,
        address: Address,
        holder: Holder,
    ) -> Result<Grant, ObjectStoreError> {
        self.inner.download_grant(repository, address, holder).await
    }

    async fn remove_batch(&self, repository: RepositoryId) -> Result<u64, ObjectStoreError> {
        self.inner.remove_batch(repository).await
    }
}

#[tokio::test]
async fn a_claim_reads_no_blob_bytes_and_carries_each_files_size_and_address() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let specs = [check("unit")];
    let body = text(&specs);
    harness.teach(&body, Ok(definitions(&specs)));
    let file = harness.definitions().file().to_string();
    land(
        &repo,
        &ada,
        "work",
        &[(&file, &body), ("src/a.txt", "hello")],
    )
    .await
    .unwrap();
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let objects = Arc::new(CountingObjects {
        inner: harness.objects.clone(),
        gets: AtomicU32::new(0),
    });
    let checks = Arc::new(PostLandChecks::new(
        PostLandChecksAdapters {
            objects: objects.clone(),
            derived: harness.derived.clone(),
            log: harness.log.clone(),
            directory: harness.directory.clone(),
            queue: harness.queue.clone(),
            planning: harness.planning.clone(),
            definitions: harness.definitions.clone(),
            owed: harness.owed.clone(),
        },
        LandingAttempts::default(),
    ));
    let jobs = JobsService::new(
        JobsAdapters {
            registry: harness.registry.clone(),
            queue: harness.queue.clone(),
            planning: harness.planning.clone(),
            cache_refs: harness.cache_refs.clone(),
            objects: objects.clone(),
            derived: harness.derived.clone(),
            log: harness.log.clone(),
            drafts: harness.drafts.clone(),
            authorisation: harness.authorisation.clone(),
            directory: harness.directory.clone(),
            principals: harness.principals.clone(),
        },
        checks,
        30,
    );

    let claimed = jobs.claim(&bot, 0).await.unwrap().unwrap();

    assert_eq!(claimed.files.len(), 2);
    let a = claimed
        .files
        .iter()
        .find(|f| f.path.to_string() == "src/a.txt")
        .unwrap();
    assert_eq!(a.size, 5);
    assert_eq!(a.address, Address::of(b"hello"));
    assert_eq!(objects.gets.load(Ordering::SeqCst), 0);
}
