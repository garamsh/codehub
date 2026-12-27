//! Files above 8 MiB (ADR 0113 "Large files", ADR 0126): what a registration answers, what the
//! `worker` names and when another takes a file over, and that a file is recorded only once it is
//! named.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use adapter_memory::MemoryObjectStore;
use app::domain::ledger::changeset::Change;
use app::domain::organisation::principal::Caller;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::file::{File, FileKind};
use app::domain::store::path::{Component, Prefix};
use app::domain::store::upload::{HeldBy, UploadId};
use app::port::driven::organisation::membership::{Access, Role};
use app::port::driven::store::content_holds::{ContentHolds, Registered, UploadGrant};
use app::port::driven::store::incoming_uploads::{IncomingUploads, IncomingUploadsError};
use app::port::driven::store::object_store::{
    Grant, Holder, ObjectStore, ObjectStoreError, Written,
};
use app::port::driving::organisation::members::Members;
use app::port::driving::store::upload::{ACCEPT_BYTES, Registering, UploadAnswer};
use app::port::driving::workspaces::source_control::{
    Landing, SourceControl, SourceControlError, WorkspaceError,
};
use app::use_case::organisation::administration::Administration;
use app::use_case::organisation::members::{MembersAdapters, MembersService};
use app::use_case::store::large_files::{CLAIM, LargeFileNaming};
use app::use_case::store::upload::{ABANDONED_AFTER, SweepPorts, UploadSweep, grant_uploads};
use chunking::{Chunk, ChunkList};
use sha2::{Digest, Sha256};

use crate::contract::uploads::{draft_of, ports};
use crate::contract::{At, Deployment, Repo, draft};

const MIB: usize = 1024 * 1024;

/// Three chunks of 4 MiB, 4 MiB and 1 MiB, distinct for each `seed`, and their list.
fn chunks(seed: u8) -> (Vec<Vec<u8>>, ChunkList) {
    chunks_of(seed, &[4 * MIB, 4 * MIB, MIB])
}

/// Chunks of `lengths`, distinct for each `seed`, and their list.
fn chunks_of(seed: u8, lengths: &[usize]) -> (Vec<Vec<u8>>, ChunkList) {
    let bytes: Vec<Vec<u8>> = lengths
        .iter()
        .copied()
        .enumerate()
        .map(|(index, length)| {
            (0..length)
                .map(|at| u8::try_from((at * 31 + index * 7 + usize::from(seed)) % 251).unwrap())
                .collect()
        })
        .collect();
    let list = ChunkList::new(
        bytes
            .iter()
            .map(|chunk| Chunk {
                length: u32::try_from(chunk.len()).unwrap(),
                digest: Sha256::digest(chunk).into(),
            })
            .collect(),
    )
    .unwrap();
    (bytes, list)
}

/// The SHA-256 of the whole file of `chunks`.
fn whole(chunks: &[Vec<u8>]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for chunk in chunks {
        hasher.update(chunk);
    }
    hasher.finalize().into()
}

/// The file whose chunk list is `list`.
fn chunked(list: &ChunkList) -> File {
    File {
        kind: FileKind::Regular,
        chunked: true,
        content: Address::of(&list.encode()),
    }
}

/// Grants `held_by` an upload of each of `contents` at `now`, and stands in for its client sending
/// the bytes under each; returns the uploads.
async fn upload<D: Deployment>(
    repo: &Repo<'_, D>,
    held_by: &HeldBy,
    contents: &[Vec<u8>],
    now: i64,
) -> Vec<UploadId> {
    let asked: Vec<_> = contents
        .iter()
        .map(|bytes| app::port::driving::store::upload::Upload {
            address: Address::of(bytes),
            size: bytes.len() as u64,
        })
        .collect();
    let answers = grant_uploads(
        &ports(repo.harness),
        repo.id,
        held_by,
        &BTreeSet::new(),
        Holder::Client,
        &asked,
        ACCEPT_BYTES,
        now,
    )
    .await
    .unwrap();
    let mut uploads = Vec::new();
    for (answer, bytes) in answers.into_iter().zip(contents) {
        match answer {
            UploadAnswer::Granted { upload, .. } => {
                repo.harness
                    .objects()
                    .arrive(repo.id, upload, bytes.clone());
                uploads.push(upload);
            }
            held @ UploadAnswer::Held(_) => panic!("not granted: {held:?}"),
        }
    }
    uploads
}

/// Registers, for `caller`'s draft `name` at `now`, the file of `list` at `path`, stated as `size`
/// bytes.
async fn register<D: Deployment>(
    repo: &Repo<'_, D>,
    caller: &Caller,
    name: &str,
    path: &str,
    list: &ChunkList,
    size: u64,
    now: i64,
) -> (app::domain::store::upload::RegisteredFileId, Registered) {
    repo.harness
        .source_control()
        .register_file(
            caller,
            repo.id,
            &draft(name),
            path.parse().unwrap(),
            Registering {
                list: list.clone(),
                size,
            },
            now,
        )
        .await
        .unwrap()
}

/// The `worker`'s naming over `deployment`'s ports, at `now`.
fn naming<D: Deployment>(deployment: &D, now: i64) -> LargeFileNaming<At> {
    LargeFileNaming {
        ports: ports(deployment),
        environment: Arc::new(At(now)),
    }
}

/// Stages the file of `list` at `path` in `caller`'s draft `name`.
async fn stage<D: Deployment>(
    repo: &Repo<'_, D>,
    caller: &Caller,
    name: &str,
    path: &str,
    list: &ChunkList,
) -> Result<(), SourceControlError> {
    repo.harness
        .source_control()
        .stage(
            caller,
            repo.id,
            &draft(name),
            path.parse().unwrap(),
            Change::File(chunked(list)),
            Vec::new(),
        )
        .await
}

fn seconds(duration: std::time::Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap()
}

/// A file above 8 MiB whose chunks and list a draft holds by accepted uploads is not recorded
/// until the `worker` has named it for the draft; then it is, and the name it gave is the whole
/// file's SHA-256.
pub async fn a_large_file_is_recorded_only_once_the_worker_has_named_it<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let work = draft_of(&ada, "work");
    let (bytes, list) = chunks(1);
    // Held as an earlier client held them: each chunk and the list accepted as content.
    for content in bytes.iter().chain([&list.encode()]) {
        repo.harness
            .objects()
            .put(repo.id, content.clone())
            .await
            .unwrap();
        repo.hold(&work, Address::of(content)).await;
    }
    let list_address = Address::of(&list.encode());

    assert_eq!(
        stage(&repo, &ada, "work", "big.bin", &list).await,
        Err(WorkspaceError::ObjectMissing(list_address).into())
    );
    let (id, registered) = register(&repo, &ada, "work", "big.bin", &list, list.size(), 1).await;
    assert_eq!(registered, Registered::Pending);
    assert_eq!(
        stage(&repo, &ada, "work", "big.bin", &list).await,
        Err(WorkspaceError::ObjectMissing(list_address).into())
    );

    assert!(naming(&deployment, 2).step().await.unwrap());
    assert_eq!(
        deployment
            .source_control()
            .registered_file(&ada, repo.id, id)
            .await
            .unwrap(),
        Some(Registered::Named(whole(&bytes)))
    );
    // The control: the same stage, once the file is named.
    assert_eq!(stage(&repo, &ada, "work", "big.bin", &list).await, Ok(()));
}

/// The incoming uploads of a repository, which fail to read after `reads` reads, as a `worker`
/// that stops partway does.
struct Stopping {
    inner: Arc<dyn IncomingUploads>,
    reads: AtomicUsize,
}

#[async_trait::async_trait]
impl IncomingUploads for Stopping {
    async fn grant(
        &self,
        repository: RepositoryId,
        upload: UploadId,
        address: Address,
        size: u64,
        holder: Holder,
    ) -> Result<Grant, IncomingUploadsError> {
        self.inner
            .grant(repository, upload, address, size, holder)
            .await
    }

    async fn read(
        &self,
        repository: RepositoryId,
        upload: UploadId,
    ) -> Result<Option<Vec<u8>>, IncomingUploadsError> {
        let left = self.reads.fetch_sub(1, Ordering::SeqCst);
        if left == 0 {
            return Err(IncomingUploadsError("the worker stopped".to_owned()));
        }
        self.inner.read(repository, upload).await
    }

    async fn remove(
        &self,
        repository: RepositoryId,
        uploads: &[UploadId],
    ) -> Result<(), IncomingUploadsError> {
        self.inner.remove(repository, uploads).await
    }

    async fn remove_batch(&self, repository: RepositoryId) -> Result<u64, IncomingUploadsError> {
        self.inner.remove_batch(repository).await
    }
}

/// A `worker` that stops after putting the first chunk leaves its claim; no other takes the file
/// while the claim holds, and one takes it over once the claim has ended, starts over and names
/// it.
pub async fn a_file_a_stopped_worker_was_naming_is_named_by_another_once_its_claim_ends<
    D: Deployment,
>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let work = draft_of(&ada, "work");
    let (bytes, list) = chunks(2);
    let uploads = upload(&repo, &work, &bytes, 0).await;
    let (id, _) = register(&repo, &ada, "work", "big.bin", &list, list.size(), 10).await;
    let mut stopping = ports(&deployment);
    stopping.incoming = Arc::new(Stopping {
        inner: deployment.objects().clone(),
        reads: AtomicUsize::new(1),
    });
    let stopped = LargeFileNaming {
        ports: stopping,
        environment: Arc::new(At(20)),
    };
    assert!(stopped.step().await.is_err());
    // It put the first chunk and removed its upload before it stopped.
    let left: BTreeSet<UploadId> = deployment.objects().uploads(repo.id).into_iter().collect();
    assert_eq!(left, uploads.iter().skip(1).copied().collect());
    let claim = seconds(CLAIM);

    // The control: while the claim holds, no other worker takes the file.
    assert!(!naming(&deployment, 20 + claim).step().await.unwrap());
    let state = || async {
        deployment
            .source_control()
            .registered_file(&ada, repo.id, id)
            .await
            .unwrap()
    };
    assert_eq!(state().await, Some(Registered::Pending));

    assert!(naming(&deployment, 21 + claim).step().await.unwrap());
    assert_eq!(state().await, Some(Registered::Named(whole(&bytes))));
    assert!(deployment.objects().uploads(repo.id).is_empty());
}

/// Another principal's question after a registration is answered as one after a registration
/// that never was; the registrant's own is answered.
pub async fn another_principals_registration_is_answered_as_none<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let bob = deployment.caller("bob").await;
    let repo = deployment.repository(&ada, "acme").await;
    add_writer(&deployment, &ada, &bob, Prefix::whole()).await;
    let (bytes, list) = chunks(3);
    upload(&repo, &draft_of(&ada, "work"), &bytes, 0).await;
    let (id, _) = register(&repo, &ada, "work", "big.bin", &list, list.size(), 1).await;
    let asked = |caller: Caller| {
        let source_control = deployment.source_control();
        async move {
            source_control
                .registered_file(&caller, repo.id, id)
                .await
                .unwrap()
        }
    };

    assert_eq!(asked(bob).await, None);
    // The control: the registrant is answered.
    assert_eq!(asked(ada).await, Some(Registered::Pending));
}

/// Makes `member` a member of `acme` who may write `prefix` of `app`, as `admin`.
async fn add_writer<D: Deployment>(
    deployment: &D,
    admin: &Caller,
    member: &Caller,
    prefix: Prefix,
) {
    let members = MembersService::new(
        MembersAdapters {
            directory: deployment.directory().clone(),
            authorisation: deployment.authorisation().clone(),
            membership: deployment.membership().clone(),
            principals: deployment.principals().clone(),
        },
        Administration::BuiltIn,
    );
    let acme = "acme".parse().unwrap();
    members
        .add_member(admin, &acme, member.principal().id(), Role::Member)
        .await
        .unwrap();
    members
        .add_grant(
            admin,
            &acme,
            member.principal().id(),
            &"app".parse().unwrap(),
            prefix,
            Access::Write,
        )
        .await
        .unwrap();
}

/// A chunk of the file a path holds is not uploaded again by a caller that may read the path; one
/// that may not is answered missing for it, as for a chunk nothing holds.
pub async fn a_chunk_kept_at_a_path_the_caller_may_not_read_is_missing<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let bob = deployment.caller("bob").await;
    let repo = deployment.repository(&ada, "acme").await;
    add_writer(
        &deployment,
        &ada,
        &bob,
        Prefix::new(vec![Component::new(b"open".to_vec()).unwrap()]),
    )
    .await;
    let (bytes, list) = chunks(4);
    upload(&repo, &draft_of(&ada, "base"), &bytes, 0).await;
    register(&repo, &ada, "base", "secret/big.bin", &list, list.size(), 1).await;
    assert!(naming(&deployment, 2).step().await.unwrap());
    stage(&repo, &ada, "base", "secret/big.bin", &list)
        .await
        .unwrap();
    repo.land(&ada, &draft("base"), "base").await.unwrap();
    let all: Vec<Address> = list
        .chunks()
        .iter()
        .map(|chunk| Address::from_digest(chunk.digest))
        .collect();

    let (_, answer) = register(&repo, &bob, "work", "secret/big.bin", &list, list.size(), 3).await;
    assert_eq!(answer, Registered::Missing(all));
    // The control: the same chunks at the same path, for a caller that may read it.
    let (_, answer) = register(&repo, &ada, "work", "secret/big.bin", &list, list.size(), 3).await;
    assert_eq!(answer, Registered::Pending);
}

/// A list whose stated size is not what its chunks add up to is refused when it is registered, and
/// one whose chunk is not as long as the list says is refused by the `worker`; neither is named.
pub async fn a_list_that_misstates_a_size_is_refused<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let (bytes, list) = chunks(5);
    for name in ["right", "stated", "long"] {
        upload(&repo, &draft_of(&ada, name), &bytes, 0).await;
    }

    let (_, stated) = register(&repo, &ada, "stated", "big.bin", &list, list.size() + 1, 1).await;
    assert!(matches!(stated, Registered::Refused(_)), "{stated:?}");

    let mut longer = list.chunks().to_vec();
    if let Some(last) = longer.last_mut() {
        last.length += 1;
    }
    let longer = ChunkList::new(longer).unwrap();
    let (long_id, long) = register(&repo, &ada, "long", "big.bin", &longer, longer.size(), 1).await;
    assert_eq!(long, Registered::Pending);
    // The control: the true list, for another draft, is named.
    let (right_id, _) = register(&repo, &ada, "right", "big.bin", &list, list.size(), 1).await;
    while naming(&deployment, 2).step().await.unwrap() {}

    let state = |id| {
        let source_control = deployment.source_control();
        let ada = ada.clone();
        async move {
            source_control
                .registered_file(&ada, repo.id, id)
                .await
                .unwrap()
        }
    };
    assert!(
        matches!(state(long_id).await, Some(Registered::Refused(_))),
        "{:?}",
        state(long_id).await
    );
    assert_eq!(
        state(right_id).await,
        Some(Registered::Named(whole(&bytes)))
    );
}

/// The uploads of a pending registration's chunks stay a day after their URLs expired, which the
/// sweep removes another upload at, and the `worker` names the file from them then.
pub async fn the_sweep_leaves_the_uploads_of_a_pending_registration<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("work"), &[("open.txt", "open")])
        .await;
    let work = draft_of(&ada, "work");
    let (bytes, list) = chunks(6);
    let kept = upload(&repo, &work, &bytes, 0).await;
    let abandoned = upload(&repo, &work, &[b"abandoned".to_vec()], 0).await;
    let (id, _) = register(&repo, &ada, "work", "big.bin", &list, list.size(), 1).await;
    let expires_at = match grant_uploads(
        &ports(&deployment),
        repo.id,
        &draft_of(&ada, "probe"),
        &BTreeSet::new(),
        Holder::Client,
        &[app::port::driving::store::upload::Upload {
            address: Address::of(b"probe"),
            size: 5,
        }],
        ACCEPT_BYTES,
        0,
    )
    .await
    .unwrap()
    .remove(0)
    {
        UploadAnswer::Granted { grant, .. } => grant.expires_at,
        held @ UploadAnswer::Held(_) => panic!("not granted: {held:?}"),
    };
    let after = expires_at + seconds(ABANDONED_AFTER) + 1;

    UploadSweep {
        ports: SweepPorts {
            incoming: deployment.objects().clone(),
            holds: deployment.holds().clone(),
            drafts: deployment.drafts().clone(),
            queue: deployment.queue().clone(),
        },
        environment: Arc::new(At(after)),
    }
    .sweep()
    .await;

    let left: BTreeSet<UploadId> = deployment.objects().uploads(repo.id).into_iter().collect();
    assert_eq!(left, kept.iter().copied().collect());
    assert!(!left.contains(&abandoned[0]));
    assert!(naming(&deployment, after).step().await.unwrap());
    assert_eq!(
        deployment
            .source_control()
            .registered_file(&ada, repo.id, id)
            .await
            .unwrap(),
        Some(Registered::Named(whole(&bytes)))
    );
}

/// The registrations of a holder that ended go with its holds, and no `worker` names them then.
pub async fn the_registrations_of_an_ended_holder_go_with_its_holds<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("open"), &[("open.txt", "open")])
        .await;
    let (bytes, list) = chunks(7);
    let mut ids = Vec::new();
    for name in ["open", "closed"] {
        upload(&repo, &draft_of(&ada, name), &bytes, 0).await;
        ids.push(
            register(&repo, &ada, name, "big.bin", &list, list.size(), 1)
                .await
                .0,
        );
    }
    let later = 1 + seconds(app::use_case::store::upload::HOLD_OUTLIVES) + 1;

    UploadSweep {
        ports: SweepPorts {
            incoming: deployment.objects().clone(),
            holds: deployment.holds().clone(),
            drafts: deployment.drafts().clone(),
            queue: deployment.queue().clone(),
        },
        environment: Arc::new(At(later)),
    }
    .sweep()
    .await;

    let state = |id| {
        let source_control = deployment.source_control();
        let ada = ada.clone();
        async move {
            source_control
                .registered_file(&ada, repo.id, id)
                .await
                .unwrap()
        }
    };
    assert_eq!(state(ids[1]).await, None);
    // The control: the open draft's stays, and is the only one named.
    assert!(naming(&deployment, later).step().await.unwrap());
    assert!(!naming(&deployment, later).step().await.unwrap());
    assert!(matches!(state(ids[0]).await, Some(Registered::Named(_))));
}

/// The sweep of uploads and holds over `deployment`'s ports, at `now`.
async fn sweep<D: Deployment>(deployment: &D, now: i64) {
    UploadSweep {
        ports: SweepPorts {
            incoming: deployment.objects().clone(),
            holds: deployment.holds().clone(),
            drafts: deployment.drafts().clone(),
            queue: deployment.queue().clone(),
        },
        environment: Arc::new(At(now)),
    }
    .sweep()
    .await;
}

/// Writes for `held_by` a grant at `now` of an upload of each of `contents`, standing 900
/// seconds as a store's URL does, and stands in for its client sending the bytes under each. The
/// uploads' ids are drawn from `round`, which no two calls of one test share. Unlike [`upload`],
/// whose grants stand by the store's clock, these stand by the test's.
async fn send<D: Deployment>(
    repo: &Repo<'_, D>,
    held_by: &HeldBy,
    contents: &[Vec<u8>],
    now: i64,
    round: usize,
) {
    for (index, bytes) in contents.iter().enumerate() {
        let mut id = [0_u8; 16];
        id[..8].copy_from_slice(&u64::try_from(round).unwrap().to_be_bytes());
        id[8..].copy_from_slice(&u64::try_from(index).unwrap().to_be_bytes());
        let upload = UploadId::from_bytes(id);
        repo.harness
            .holds()
            .grant(
                repo.id,
                &[UploadGrant {
                    upload,
                    held_by: held_by.clone(),
                    address: Address::of(bytes),
                    size: bytes.len() as u64,
                    expires_at: now + 900,
                }],
            )
            .await
            .unwrap();
        repo.harness
            .objects()
            .arrive(repo.id, upload, bytes.clone());
    }
}

/// A file whose chunks are uploaded more slowly than a grant stands, one chunk every 400 seconds
/// under grants of 900 and the file registered after each, is pending by the registration after
/// its last chunk, and named: each registration answered missing holds what was uploaded by then.
pub async fn a_file_uploaded_more_slowly_than_a_grant_stands_is_named<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let work = draft_of(&ada, "work");
    let (bytes, list) = chunks_of(8, &[2 * MIB; 5]);

    let mut now = 0;
    let mut answer = Registered::Missing(bytes.iter().map(|chunk| Address::of(chunk)).collect());
    for round in 0..bytes.len() {
        let Registered::Missing(missing) = &answer else {
            break;
        };
        let next = bytes
            .iter()
            .find(|chunk| Address::of(chunk) == missing[0])
            .unwrap();
        send(&repo, &work, std::slice::from_ref(next), now, round).await;
        answer = register(&repo, &ada, "work", "big.bin", &list, list.size(), now)
            .await
            .1;
        now += 400;
    }
    assert_eq!(answer, Registered::Pending);

    assert!(naming(&deployment, now).step().await.unwrap());
    assert_eq!(stage(&repo, &ada, "work", "big.bin", &list).await, Ok(()));
}

/// A file named and registered again eight hours on keeps its chunk list held as long as the
/// registration: the sweep a day after the naming leaves it, and the file is staged after it.
pub async fn a_named_file_registered_again_keeps_its_list_held_past_the_sweep<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let work = draft_of(&ada, "work");
    let (bytes, list) = chunks(9);
    let hour = 60 * 60;
    send(&repo, &work, &bytes, 0, 0).await;
    let (id, _) = register(&repo, &ada, "work", "big.bin", &list, list.size(), 0).await;
    assert!(naming(&deployment, 1).step().await.unwrap());

    let (again, answer) =
        register(&repo, &ada, "work", "big.bin", &list, list.size(), 8 * hour).await;
    assert_eq!((again, answer), (id, Registered::Named(whole(&bytes))));
    // The draft is not open, so its holds older than a day go.
    sweep(&deployment, 25 * hour).await;

    let (_, answer) = register(
        &repo,
        &ada,
        "work",
        "big.bin",
        &list,
        list.size(),
        25 * hour,
    )
    .await;
    assert_eq!(answer, Registered::Named(whole(&bytes)));
    assert_eq!(stage(&repo, &ada, "work", "big.bin", &list).await, Ok(()));
}

/// A file named whose chunk list its holder no longer holds, as where the `worker` named it by a
/// clock behind the registration's and the sweep then removed the holds it wrote, is not answered
/// named when it is registered again: it is missing its chunks, and once they are uploaded it is
/// named anew and staged.
pub async fn a_named_file_whose_list_is_no_longer_held_is_named_anew<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let work = draft_of(&ada, "work");
    let (bytes, list) = chunks(10);
    send(&repo, &work, &bytes, 0, 0).await;
    register(&repo, &ada, "work", "big.bin", &list, list.size(), 100).await;
    assert!(naming(&deployment, 50).step().await.unwrap());
    let later = seconds(app::use_case::store::upload::HOLD_OUTLIVES) + 60;
    sweep(&deployment, later).await;

    let (_, answer) = register(&repo, &ada, "work", "big.bin", &list, list.size(), later).await;
    assert_eq!(
        answer,
        Registered::Missing(bytes.iter().map(|chunk| Address::of(chunk)).collect())
    );
    send(&repo, &work, &bytes, later, 1).await;
    let (_, answer) = register(&repo, &ada, "work", "big.bin", &list, list.size(), later).await;
    assert_eq!(answer, Registered::Pending);
    assert!(naming(&deployment, later).step().await.unwrap());
    assert_eq!(stage(&repo, &ada, "work", "big.bin", &list).await, Ok(()));
}

/// A file refused for a size it was stated as is registered anew when it is stated as its true
/// size, and named; one the `worker` refused stays refused when it is registered again as the same
/// size.
pub async fn a_file_refused_for_its_stated_size_is_registered_anew_at_its_true_size<
    D: Deployment,
>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let (bytes, list) = chunks(11);
    for name in ["stated", "long"] {
        upload(&repo, &draft_of(&ada, name), &bytes, 0).await;
    }
    let (id, stated) = register(&repo, &ada, "stated", "big.bin", &list, list.size() + 1, 1).await;
    assert!(matches!(stated, Registered::Refused(_)), "{stated:?}");

    let (again, answer) = register(&repo, &ada, "stated", "big.bin", &list, list.size(), 2).await;
    assert_eq!((again, answer), (id, Registered::Pending));
    assert!(naming(&deployment, 3).step().await.unwrap());
    assert_eq!(stage(&repo, &ada, "stated", "big.bin", &list).await, Ok(()));

    // The control: a list whose last chunk is longer than its bytes, refused by the `worker`.
    let mut longer = list.chunks().to_vec();
    if let Some(last) = longer.last_mut() {
        last.length += 1;
    }
    let longer = ChunkList::new(longer).unwrap();
    register(&repo, &ada, "long", "big.bin", &longer, longer.size(), 1).await;
    assert!(naming(&deployment, 3).step().await.unwrap());
    let (_, answer) = register(&repo, &ada, "long", "big.bin", &longer, longer.size(), 4).await;
    assert!(matches!(answer, Registered::Refused(_)), "{answer:?}");
}

/// An object store that answers as the memory store does and records what is read from it.
struct ReadObjects {
    inner: Arc<MemoryObjectStore>,
    read: Mutex<BTreeSet<Address>>,
    /// The one object that cannot be read, where there is one.
    unreadable: Mutex<Option<Address>>,
    /// The one object answered with bytes that are not its own, where there is one.
    corrupt: Mutex<Option<Address>>,
}

impl ReadObjects {
    /// Those of `chunks` read since the last call.
    fn take(&self, chunks: &[&[Vec<u8>]]) -> usize {
        let read = std::mem::take(&mut *self.read.lock().unwrap());
        chunks
            .iter()
            .copied()
            .flatten()
            .filter(|chunk| read.contains(&Address::of(chunk)))
            .count()
    }
}

#[async_trait::async_trait]
impl ObjectStore for ReadObjects {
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
        ObjectStore::remove(&*self.inner, repository, addresses).await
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
        if *self.unreadable.lock().unwrap() == Some(address) {
            return Err(ObjectStoreError::Backend("cannot be read".to_owned()));
        }
        self.read.lock().unwrap().insert(address);
        let mut bytes = self.inner.get(repository, address).await?;
        if *self.corrupt.lock().unwrap() == Some(address) {
            bytes[0] ^= 1;
        }
        Ok(bytes)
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

    async fn download_grant(
        &self,
        repository: RepositoryId,
        address: Address,
        holder: Holder,
    ) -> Result<Grant, ObjectStoreError> {
        self.inner.download_grant(repository, address, holder).await
    }

    async fn remove_batch(&self, repository: RepositoryId) -> Result<u64, ObjectStoreError> {
        ObjectStore::remove_batch(&*self.inner, repository).await
    }
}

/// Source control whose reads of the object store are recorded.
fn reading<D: Deployment>(deployment: &D) -> (Arc<ReadObjects>, impl SourceControl + use<D>) {
    let objects = Arc::new(ReadObjects {
        inner: Arc::clone(deployment.objects()),
        read: Mutex::default(),
        unreadable: Mutex::default(),
        corrupt: Mutex::default(),
    });
    let mut assembly = deployment.assembly();
    assembly.objects = objects.clone();
    (objects, assembly.source_control())
}

/// Has the `worker` name the file of `seed` and stages it at `path` in `caller`'s draft `name`;
/// answers its chunks.
async fn stage_named<D: Deployment>(
    repo: &Repo<'_, D>,
    caller: &Caller,
    name: &str,
    path: &str,
    seed: u8,
) -> Vec<Vec<u8>> {
    let work = draft_of(caller, name);
    let (bytes, list) = chunks(seed);
    for content in bytes.iter().chain([&list.encode()]) {
        repo.harness
            .objects()
            .put(repo.id, content.clone())
            .await
            .unwrap();
        repo.hold(&work, Address::of(content)).await;
    }
    register(repo, caller, name, path, &list, list.size(), 1).await;
    assert!(naming(repo.harness, 2).step().await.unwrap());
    stage(repo, caller, name, path, &list).await.unwrap();
    bytes
}

async fn land_through(
    source_control: &impl SourceControl,
    caller: &Caller,
    repository: RepositoryId,
    name: &str,
) -> Result<(), SourceControlError> {
    let landing = Landing {
        message: name.to_owned(),
        timestamp: 0,
    };
    source_control
        .land(caller, repository, &draft(name), landing, None)
        .await
        .map(drop)
}

/// A landing that writes a named file, and one that replaces it, read none of either's chunks
/// (ADR 0126): the SHA-256 the `worker` computed is what they go by.
pub async fn a_landing_of_a_named_file_reads_none_of_its_chunks<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let (objects, source_control) = reading(&deployment);

    let first = stage_named(&repo, &ada, "first", "big.bin", 1).await;
    objects.take(&[]);
    land_through(&source_control, &ada, repo.id, "first")
        .await
        .unwrap();
    assert_eq!(objects.take(&[&first]), 0);

    let second = stage_named(&repo, &ada, "second", "big.bin", 2).await;
    objects.take(&[]);
    land_through(&source_control, &ada, repo.id, "second")
        .await
        .unwrap();
    assert_eq!(objects.take(&[&first, &second]), 0);
}

/// Files named before their SHA-256 was kept are each read once by the landing that needs them,
/// and what was read is kept though the landing then fails.
pub async fn a_file_named_with_nothing_kept_is_read_once<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let (objects, source_control) = reading(&deployment);

    // Two files, `a` read ahead of `b`.
    let a = stage_named(&repo, &ada, "both", "a.bin", 1).await;
    let b = stage_named(&repo, &ada, "both", "b.bin", 2).await;
    deployment.forget_file_sha256(repo.id).await;
    objects.take(&[]);
    *objects.unreadable.lock().unwrap() = Some(Address::of(&b[0]));
    assert!(
        land_through(&source_control, &ada, repo.id, "both")
            .await
            .is_err()
    );
    assert_eq!(objects.take(&[&a]), a.len());

    *objects.unreadable.lock().unwrap() = None;
    land_through(&source_control, &ada, repo.id, "both")
        .await
        .unwrap();
    assert_eq!(objects.take(&[&a]), 0);

    // What the landing read of `b` is kept too: replacing it reads nothing.
    let third = stage_named(&repo, &ada, "third", "b.bin", 3).await;
    objects.take(&[]);
    land_through(&source_control, &ada, repo.id, "third")
        .await
        .unwrap();
    assert_eq!(objects.take(&[&b, &third]), 0);
}

/// A chunk the store answers with other bytes than its own fails the landing that reads it:
/// `main` stays, and no SHA-256 of the file is kept.
pub async fn a_chunk_read_back_as_other_bytes_lands_nothing_and_keeps_nothing<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let (objects, source_control) = reading(&deployment);

    let bytes = stage_named(&repo, &ada, "work", "big.bin", 1).await;
    let list = Address::of(&chunks(1).1.encode());
    deployment.forget_file_sha256(repo.id).await;
    *objects.corrupt.lock().unwrap() = Some(Address::of(&bytes[1]));

    assert!(
        land_through(&source_control, &ada, repo.id, "work")
            .await
            .is_err()
    );
    assert_eq!(repo.main().await, None);
    assert_eq!(
        deployment.holds().file_sha256(repo.id, list).await.unwrap(),
        None
    );
}

/// Lines of 1 KiB, `mib` MiB of them, each starting with `tag`.
fn lines(tag: &str, mib: usize) -> String {
    (0..mib * 1024)
        .map(|line| format!("{tag} {line:>width$}\n", width = 1022 - tag.len()))
        .collect()
}

/// A merge that outgrows one blob is stored as chunks by the landing, which keeps the file's
/// SHA-256: neither it nor the next landing of the path reads them back.
pub async fn a_merged_file_stored_in_chunks_is_not_read_again<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let (objects, source_control) = reading(&deployment);

    let base = lines("base", 5);
    repo.stage(&ada, &draft("seed"), &[("log.txt", &base)])
        .await;
    repo.land(&ada, &draft("seed"), "seed").await.unwrap();
    let (above, below) = (lines("above", 2), lines("below", 2));
    let left = format!("{above}{base}");
    let right = format!("{base}{below}");
    repo.stage(&ada, &draft("left"), &[("log.txt", &left)])
        .await;
    repo.stage(&ada, &draft("right"), &[("log.txt", &right)])
        .await;
    repo.land(&ada, &draft("left"), "left").await.unwrap();
    objects.take(&[]);
    land_through(&source_control, &ada, repo.id, "right")
        .await
        .unwrap();
    let read_by_the_merge = std::mem::take(&mut *objects.read.lock().unwrap());

    let merged = format!("{above}{base}{below}");
    let list = ChunkList::of(merged.as_bytes()).unwrap();
    let mut rest = merged.as_bytes();
    let merged_chunks: Vec<Vec<u8>> = list
        .chunks()
        .iter()
        .map(|chunk| {
            let (head, tail) = rest.split_at(chunk.length as usize);
            rest = tail;
            head.to_vec()
        })
        .collect();
    // The merge hashes what it holds in memory, and reads none of what it stored.
    assert!(
        !merged_chunks
            .iter()
            .any(|chunk| read_by_the_merge.contains(&Address::of(chunk)))
    );
    // The control: the merge left these very chunks.
    for chunk in &merged_chunks {
        assert!(
            ObjectStore::exists(&**deployment.objects(), repo.id, Address::of(chunk))
                .await
                .unwrap()
        );
    }
    repo.stage(&ada, &draft("after"), &[("log.txt", "short\n")])
        .await;
    objects.take(&[]);
    land_through(&source_control, &ada, repo.id, "after")
        .await
        .unwrap();
    assert_eq!(objects.take(&[&merged_chunks]), 0);
}
