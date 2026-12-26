//! Uploads and holds (ADR 0113) through the in-memory adapters, and the calls an acceptance makes
//! to the store.

#[cfg(test)]
pub mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use adapter_memory::MemoryObjectStore;
use app::domain::source::address::Address;
use app::domain::source::upload::UploadId;
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::source::incoming_uploads::{IncomingUploads, IncomingUploadsError};
use app::port::driven::source::object_store::{
    Grant, Holder, ObjectStore, ObjectStoreError, Written,
};
use app::use_case::environment::BackgroundEnvironment;
use app::use_case::source::upload::{Acceptance, UploadAnswer, UploadPorts, accept, grant_uploads};
use common::Harness;
use test_support::contract::uploads::{self, draft_of};
use test_support::contract::{Deployment, RealTime};

/// The in-memory store, counting the calls made to it by name.
struct Counted {
    store: Arc<MemoryObjectStore>,
    calls: Mutex<BTreeMap<&'static str, usize>>,
}

impl Counted {
    fn new(store: Arc<MemoryObjectStore>) -> Self {
        Self {
            store,
            calls: Mutex::default(),
        }
    }

    fn count(&self, call: &'static str) {
        *self
            .calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(call)
            .or_default() += 1;
    }

    fn calls(&self) -> BTreeMap<&'static str, usize> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait::async_trait]
impl ObjectStore for Counted {
    async fn put(
        &self,
        repository: RepositoryId,
        bytes: Vec<u8>,
    ) -> Result<Address, ObjectStoreError> {
        self.count("put");
        self.store.put(repository, bytes).await
    }

    async fn get(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<Vec<u8>, ObjectStoreError> {
        self.count("get");
        self.store.get(repository, address).await
    }

    async fn size(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<u64, ObjectStoreError> {
        self.count("size");
        self.store.size(repository, address).await
    }

    async fn exists(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<bool, ObjectStoreError> {
        self.count("exists");
        self.store.exists(repository, address).await
    }

    async fn upload_grant(
        &self,
        repository: RepositoryId,
        address: Address,
        size: u64,
        holder: Holder,
    ) -> Result<Grant, ObjectStoreError> {
        self.count("upload_grant");
        self.store
            .upload_grant(repository, address, size, holder)
            .await
    }

    async fn download_grant(
        &self,
        repository: RepositoryId,
        address: Address,
        holder: Holder,
    ) -> Result<Grant, ObjectStoreError> {
        self.count("download_grant");
        self.store.download_grant(repository, address, holder).await
    }

    async fn remove_batch(&self, repository: RepositoryId) -> Result<u64, ObjectStoreError> {
        self.count("remove_batch");
        ObjectStore::remove_batch(&*self.store, repository).await
    }

    async fn written(
        &self,
        repository: RepositoryId,
        after: Option<Address>,
        limit: usize,
    ) -> Result<Vec<Written>, ObjectStoreError> {
        self.count("written");
        self.store.written(repository, after, limit).await
    }

    async fn remove(
        &self,
        repository: RepositoryId,
        addresses: &[Address],
    ) -> Result<(), ObjectStoreError> {
        self.count("remove");
        ObjectStore::remove(&*self.store, repository, addresses).await
    }
}

#[async_trait::async_trait]
impl IncomingUploads for Counted {
    async fn grant(
        &self,
        repository: RepositoryId,
        upload: UploadId,
        address: Address,
        size: u64,
        holder: Holder,
    ) -> Result<Grant, IncomingUploadsError> {
        self.count("incoming grant");
        IncomingUploads::grant(&*self.store, repository, upload, address, size, holder).await
    }

    async fn read(
        &self,
        repository: RepositoryId,
        upload: UploadId,
    ) -> Result<Option<Vec<u8>>, IncomingUploadsError> {
        self.count("incoming read");
        self.store.read(repository, upload).await
    }

    async fn remove(
        &self,
        repository: RepositoryId,
        uploads: &[UploadId],
    ) -> Result<(), IncomingUploadsError> {
        self.count("incoming remove");
        IncomingUploads::remove(&*self.store, repository, uploads).await
    }

    async fn remove_batch(&self, repository: RepositoryId) -> Result<u64, IncomingUploadsError> {
        self.count("incoming remove_batch");
        IncomingUploads::remove_batch(&*self.store, repository).await
    }
}

#[tokio::test]
async fn an_upload_makes_the_same_calls_to_the_store_whether_or_not_it_holds_the_content() {
    let deployment = Harness::start().await;
    let ada = deployment.caller("ada").await;
    let bob = deployment.caller("bob").await;
    let repo = deployment.repository(&ada, "acme").await;
    // `shared` is in the store under Bob's accepted upload; `fresh` is in it under nothing.
    let bobs = draft_of(&bob, "work");
    let shared = uploads::upload(&repo, &bobs, "shared").await;
    uploads::accepted(&repo, &bobs, shared, RealTime.now()).await;
    let work = draft_of(&ada, "work");
    let mut made = Vec::new();
    for (content, stored) in [("shared", true), ("fresh", false)] {
        let address = Address::of(content.as_bytes());
        assert_eq!(
            deployment.objects().exists(repo.id, address).await.unwrap(),
            stored
        );
        let counted = Arc::new(Counted::new(deployment.objects().clone()));
        let ports = UploadPorts {
            incoming: counted.clone(),
            objects: counted.clone(),
            marks: deployment.marks().clone(),
            holds: deployment.holds().clone(),
        };

        let granted = grant_uploads(
            &ports,
            repo.id,
            &work,
            Holder::Client,
            &[(address, content.len() as u64)],
            1024,
        )
        .await
        .unwrap();
        let [UploadAnswer::Granted { upload, .. }] = granted[..] else {
            panic!("{content} was not granted: {granted:?}");
        };
        deployment
            .objects()
            .arrive(repo.id, upload, content.as_bytes().to_vec());
        let answered = accept(&ports, repo.id, &work, &[upload], RealTime.now()).await;

        assert_eq!(answered, Ok(vec![(upload, Acceptance::Accepted(address))]));
        made.push(counted.calls());
    }

    assert_eq!(made[0], made[1]);
    // The control: the calls counted are those that read, put and remove the bytes.
    assert_eq!(
        made[0],
        BTreeMap::from([
            ("incoming grant", 1),
            ("incoming read", 1),
            ("incoming remove", 1),
            ("put", 1),
        ])
    );
}

#[tokio::test]
async fn another_holders_upload_and_one_never_granted_are_answered_alike() {
    uploads::another_holders_upload_and_one_never_granted_are_answered_alike::<Harness>().await;
}

#[tokio::test]
async fn two_holders_of_the_same_bytes_each_hold_them_whichever_is_accepted_first() {
    uploads::two_holders_of_the_same_bytes_each_hold_them_whichever_is_accepted_first::<Harness>()
        .await;
}

#[tokio::test]
async fn what_a_holder_holds_is_not_granted_again() {
    uploads::what_a_holder_holds_is_not_granted_again::<Harness>().await;
}

#[tokio::test]
async fn an_acceptance_asked_for_twice_is_answered_alike() {
    uploads::an_acceptance_asked_for_twice_is_answered_alike::<Harness>().await;
}

#[tokio::test]
async fn an_abandoned_upload_is_removed_a_day_after_its_url_expires() {
    uploads::an_abandoned_upload_is_removed_a_day_after_its_url_expires::<Harness>().await;
}

#[tokio::test]
async fn the_holds_of_an_ended_holder_go_a_day_after_they_were_accepted() {
    uploads::the_holds_of_an_ended_holder_go_a_day_after_they_were_accepted::<Harness>().await;
}

#[tokio::test]
async fn a_hold_accepted_again_keeps_the_later_time() {
    uploads::a_hold_accepted_again_keeps_the_later_time::<Harness>().await;
}

#[tokio::test]
async fn a_repositorys_grants_and_holds_are_its_own() {
    uploads::a_repositorys_grants_and_holds_are_its_own::<Harness>().await;
}
