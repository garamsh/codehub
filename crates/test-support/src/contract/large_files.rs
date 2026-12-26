//! Files above 8 MiB (ADR 0113 "Large files", ADR 0125): what a registration answers, what the
//! `worker` names and when another takes a file over, and that a file is recorded only once it is
//! named.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use app::domain::access::principal::Caller;
use app::domain::source::address::Address;
use app::domain::source::changeset::Change;
use app::domain::source::file::{File, FileKind};
use app::domain::source::path::{Component, Prefix};
use app::domain::source::upload::{HeldBy, UploadId};
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::access::membership::{Access, Role};
use app::port::driven::source::content_holds::Registered;
use app::port::driven::source::incoming_uploads::{IncomingUploads, IncomingUploadsError};
use app::port::driven::source::object_store::{Grant, Holder, ObjectStore};
use app::port::driving::access::members::Members;
use app::port::driving::source::source_control::{
    SourceControl, SourceControlError, WorkspaceError,
};
use app::port::driving::source::upload::{ACCEPT_BYTES, Registering, UploadAnswer};
use app::use_case::access::administration::Administration;
use app::use_case::access::members::{MembersAdapters, MembersService};
use app::use_case::source::large_files::{CLAIM, LargeFileNaming};
use app::use_case::source::upload::{ABANDONED_AFTER, SweepPorts, UploadSweep, grant_uploads};
use chunking::{Chunk, ChunkList};
use sha2::{Digest, Sha256};

use crate::contract::uploads::{draft_of, ports};
use crate::contract::{At, Deployment, Repo, draft};

/// Three chunks of 4 MiB, 4 MiB and 1 MiB, distinct for each `seed`, and their list.
fn chunks(seed: u8) -> (Vec<Vec<u8>>, ChunkList) {
    let mib = 1024 * 1024;
    let bytes: Vec<Vec<u8>> = [4 * mib, 4 * mib, mib]
        .into_iter()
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
        .map(|bytes| app::port::driving::source::upload::Upload {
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
) -> (app::domain::source::upload::RegisteredFileId, Registered) {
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
        &[app::port::driving::source::upload::Upload {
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
    let later = 1 + seconds(app::use_case::source::upload::HOLD_OUTLIVES) + 1;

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
