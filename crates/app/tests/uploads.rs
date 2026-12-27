//! Uploads and holds (ADR 0113) through the in-memory adapters, and the calls an acceptance makes
//! to the store.

#[cfg(test)]
pub mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use adapter_memory::MemoryObjectStore;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::upload::UploadId;
use app::port::driven::store::content_holds::ContentHolds;
use app::port::driven::store::incoming_uploads::{IncomingUploads, IncomingUploadsError};
use app::port::driven::store::object_store::{
    Grant, Holder, ObjectStore, ObjectStoreError, Written,
};
use app::port::driving::store::upload::{Acceptance, Upload, UploadAnswer};
use app::use_case::environment::BackgroundEnvironment;
use app::use_case::store::upload::{UploadPorts, accept, grant_uploads};
use common::Harness;
use test_support::contract::uploads::{self, draft_of};
use test_support::contract::{Deployment, RealTime};

/// The in-memory store, counting the calls made to it by name, and failing each put past `puts`.
struct Counted {
    store: Arc<MemoryObjectStore>,
    calls: Mutex<BTreeMap<&'static str, usize>>,
    puts: usize,
}

impl Counted {
    fn new(store: Arc<MemoryObjectStore>) -> Self {
        Self::failing_after(store, usize::MAX)
    }

    fn failing_after(store: Arc<MemoryObjectStore>, puts: usize) -> Self {
        Self {
            store,
            calls: Mutex::default(),
            puts,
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
        if self.calls().get("put").copied().unwrap_or_default() > self.puts {
            return Err(ObjectStoreError::Backend("the put failed".to_owned()));
        }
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
            &BTreeSet::new(),
            Holder::Client,
            &[Upload {
                address,
                size: content.len() as u64,
            }],
            1024,
            0,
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

/// An acceptance cut short keeps what it held before: its holds are written a hundred uploads at a
/// time, and asking again answers those accepted without reading them (issue #502).
#[tokio::test]
async fn an_acceptance_cut_short_keeps_the_holds_it_wrote() {
    let deployment = Harness::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let work = draft_of(&ada, "work");
    let mut sent = Vec::new();
    for index in 0..150 {
        let content = format!("content {index}");
        sent.push((
            uploads::upload(&repo, &work, &content).await,
            Address::of(content.as_bytes()),
        ));
    }
    let ids: Vec<UploadId> = sent.iter().map(|(upload, _)| *upload).collect();
    let addresses: Vec<Address> = sent.iter().map(|(_, address)| *address).collect();
    let failing = Arc::new(Counted::failing_after(deployment.objects().clone(), 120));
    let ports = UploadPorts {
        incoming: failing.clone(),
        objects: failing,
        marks: deployment.marks().clone(),
        holds: deployment.holds().clone(),
    };

    assert!(accept(&ports, repo.id, &work, &ids, 1).await.is_err());
    let held = deployment
        .holds()
        .held(repo.id, &work, &addresses)
        .await
        .unwrap();
    assert_eq!(held.len(), 100);
    assert_eq!(deployment.objects().uploads(repo.id).len(), 50);

    // Asked again, the hundred held are accepted without being read, and the rest as they are.
    let counted = Arc::new(Counted::new(deployment.objects().clone()));
    let ports = UploadPorts {
        incoming: counted.clone(),
        objects: counted.clone(),
        marks: deployment.marks().clone(),
        holds: deployment.holds().clone(),
    };
    let answered = accept(&ports, repo.id, &work, &ids, 2).await.unwrap();
    assert!(
        answered
            .iter()
            .all(|(_, acceptance)| matches!(acceptance, Acceptance::Accepted(_))),
        "{answered:?}"
    );
    assert_eq!(counted.calls().get("put"), Some(&50));
}

/// An acceptance of large uploads writes their holds every 32 MiB as well as every hundred, so one
/// cut short keeps what it held before (issue #502).
#[tokio::test]
async fn an_acceptance_of_large_uploads_writes_their_holds_every_32_mib() {
    let deployment = Harness::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let work = draft_of(&ada, "work");
    let contents: Vec<Vec<u8>> = (0..40_u8).map(|index| vec![index; 1 << 20]).collect();
    let asked: Vec<Upload> = contents
        .iter()
        .map(|bytes| Upload {
            address: Address::of(bytes),
            size: bytes.len() as u64,
        })
        .collect();
    let ports = UploadPorts {
        incoming: deployment.objects().clone(),
        objects: deployment.objects().clone(),
        marks: deployment.marks().clone(),
        holds: deployment.holds().clone(),
    };
    let granted = grant_uploads(
        &ports,
        repo.id,
        &work,
        &BTreeSet::new(),
        Holder::Client,
        &asked,
        u64::MAX,
        0,
    )
    .await
    .unwrap();
    let mut ids = Vec::new();
    for (answer, bytes) in granted.iter().zip(&contents) {
        let UploadAnswer::Granted { upload, .. } = answer else {
            panic!("not granted: {answer:?}");
        };
        deployment.objects().arrive(repo.id, *upload, bytes.clone());
        ids.push(*upload);
    }
    assert_eq!(ids.len(), 40);
    let failing = Arc::new(Counted::failing_after(deployment.objects().clone(), 35));
    let ports = UploadPorts {
        incoming: failing.clone(),
        objects: failing,
        ..ports
    };

    assert!(accept(&ports, repo.id, &work, &ids, 1).await.is_err());
    let addresses: Vec<Address> = asked.iter().map(|upload| upload.address).collect();
    let held = deployment
        .holds()
        .held(repo.id, &work, &addresses)
        .await
        .unwrap();
    assert_eq!(held.len(), 32);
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
async fn a_held_answer_takes_the_hold_anew_so_the_sweep_leaves_it() {
    uploads::a_held_answer_takes_the_hold_anew_so_the_sweep_leaves_it::<Harness>().await;
}

#[tokio::test]
async fn content_larger_than_one_acceptance_takes_is_refused_at_its_grant() {
    uploads::content_larger_than_one_acceptance_takes_is_refused_at_its_grant::<Harness>().await;
}

#[tokio::test]
async fn a_repositorys_grants_and_holds_are_its_own() {
    uploads::a_repositorys_grants_and_holds_are_its_own::<Harness>().await;
}

#[tokio::test]
async fn each_holders_lookups_answer_from_its_own_rows_alone() {
    uploads::each_holders_lookups_answer_from_its_own_rows_alone::<Harness>().await;
}
