//! Collection (ADR 0083): what a sweep keeps, what it marks and when it deletes, and the marks a
//! reference removes or is refused by.

use std::collections::BTreeSet;

use app::domain::checks::job::CacheRef;
use app::domain::source::address::Address;
use app::domain::source::changeset::Change;
use app::domain::source::file::{File, FileKind};
use app::domain::source::path::{Component, Prefix};
use app::domain::source::tree::{Entry, Tree};
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::checks::cache_refs::CacheRefs;
use app::port::driven::source::collection_marks::{CollectionMarks, Mark};
use app::port::driven::source::object_store::ObjectStore;
use app::port::driving::source::source_control::{
    SourceControl, SourceControlError, WorkspaceError,
};
use app::use_case::environment::BackgroundEnvironment;
use app::use_case::source::collection::{Collect, Collected, CollectionPorts, GRACE};
use app::use_case::tenancy::bundle_writing::Unstopped;

use crate::contract::{Deployment, RealTime, draft};

/// The grace of the sweeps, in seconds.
const GRACE_SECONDS: i64 = 7 * 24 * 60 * 60;

/// A time after every object a test writes is older than a grace.
fn start() -> i64 {
    RealTime.now() + GRACE_SECONDS + 60
}

fn ports<D: Deployment>(deployment: &D) -> CollectionPorts {
    CollectionPorts {
        objects: deployment.objects().clone(),
        marks: deployment.marks().clone(),
        log: deployment.log().clone(),
        drafts: deployment.drafts().clone(),
        cache_refs: deployment.cache_refs().clone(),
        queue: deployment.queue().clone(),
    }
}

/// Sweeps `repository` as of `now`, with the default grace.
async fn sweep<D: Deployment>(deployment: &D, repository: RepositoryId, now: i64) -> Collected {
    assert_eq!(GRACE.as_secs(), GRACE_SECONDS.unsigned_abs());
    Collect {
        ports: &ports(deployment),
        grace: GRACE,
        progress: &Unstopped,
    }
    .run(repository, now)
    .await
    .unwrap()
}

async fn held<D: Deployment>(deployment: &D, repository: RepositoryId, content: &str) -> bool {
    deployment
        .objects()
        .exists(repository, Address::of(content.as_bytes()))
        .await
        .unwrap()
}

async fn marks<D: Deployment>(deployment: &D, repository: RepositoryId) -> Vec<Mark> {
    let mut marks = deployment.marks().marks(repository).await.unwrap();
    marks.sort_by_key(|mark| mark.address);
    marks
}

fn regular(content: Address) -> File {
    File {
        chunked: false,
        kind: FileKind::Regular,
        content,
    }
}

/// What a changeset on `main`, an older changeset, an open workspace and a cache ref's tree
/// reference is never marked, sweep after sweep.
pub async fn nothing_reachable_is_marked<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    repo.stage(
        &ada,
        &draft("one"),
        &[("a.txt", "first"), ("dir/b.txt", "second")],
    )
    .await;
    repo.land(&ada, &draft("one"), "one").await.unwrap();
    repo.stage(&ada, &draft("two"), &[("a.txt", "replaced")])
        .await;
    repo.land(&ada, &draft("two"), "two").await.unwrap();
    repo.stage(&ada, &draft("open"), &[("c.txt", "staged")])
        .await;
    let output = repo.upload("output").await;
    let tree = Tree {
        entries: [(
            Component::new(b"out".to_vec()).unwrap(),
            Entry::File(regular(output)),
        )]
        .into(),
    };
    let tree = deployment
        .objects()
        .put(repo.id, tree.encode().unwrap())
        .await
        .unwrap();
    let set = deployment
        .cache_refs()
        .advance_cache_ref(
            repo.id,
            &Prefix::whole(),
            &"cache".parse().unwrap(),
            None,
            CacheRef {
                tree,
                changeset: repo.main().await.unwrap(),
            },
        )
        .await
        .unwrap();
    assert!(set);
    let start = start();

    let first = sweep(&deployment, repo.id, start).await;
    let second = sweep(&deployment, repo.id, start + GRACE_SECONDS).await;

    assert_eq!(
        (first, second),
        (Collected::default(), Collected::default())
    );
    for content in ["first", "second", "replaced", "staged", "output"] {
        assert!(held(&deployment, repo.id, content).await, "{content}");
    }
    assert!(deployment.objects().exists(repo.id, tree).await.unwrap());
    assert!(marks(&deployment, repo.id).await.is_empty());
}

/// An upload nothing references is marked by one sweep and deleted by the first sweep a grace
/// later, not before.
pub async fn an_abandoned_upload_is_deleted_a_grace_after_it_was_marked<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    repo.upload("abandoned").await;
    let start = start();

    let first = sweep(&deployment, repo.id, start).await;
    assert_eq!(first.marked, 1);
    assert!(held(&deployment, repo.id, "abandoned").await);

    let early = sweep(&deployment, repo.id, start + GRACE_SECONDS - 1).await;
    assert_eq!(early, Collected::default());
    assert!(held(&deployment, repo.id, "abandoned").await);

    let due = sweep(&deployment, repo.id, start + GRACE_SECONDS).await;
    assert_eq!(due.deleted, 1);
    assert!(!held(&deployment, repo.id, "abandoned").await);
    assert!(marks(&deployment, repo.id).await.is_empty());
}

/// An object staged after a sweep marked it loses its mark, and the next sweep keeps it.
pub async fn a_reference_between_the_passes_keeps_the_object<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    repo.upload("late").await;
    let start = start();
    assert_eq!(sweep(&deployment, repo.id, start).await.marked, 1);

    repo.stage(&ada, &draft("late"), &[("late.txt", "late")])
        .await;
    assert!(marks(&deployment, repo.id).await.is_empty());

    let next = sweep(&deployment, repo.id, start + GRACE_SECONDS).await;
    assert_eq!(next, Collected::default());
    assert!(held(&deployment, repo.id, "late").await);
}

/// An object a sweep has claimed is answered as missing, and the sweep that comes next deletes it.
pub async fn a_claimed_object_is_answered_as_missing<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let content = repo.upload("claimed").await;
    let start = start();
    deployment
        .marks()
        .mark(repo.id, &[content], start)
        .await
        .unwrap();
    assert_eq!(
        deployment.marks().claim(repo.id, &[content]).await.unwrap(),
        vec![content]
    );

    let staged = deployment
        .source_control()
        .stage(
            &ada,
            repo.id,
            &draft("late"),
            "late.txt".parse().unwrap(),
            Change::File(regular(content)),
            Vec::new(),
        )
        .await;

    assert_eq!(
        staged,
        Err(SourceControlError::Workspace(
            WorkspaceError::ObjectMissing(content)
        ))
    );
    let next = sweep(&deployment, repo.id, start).await;
    assert_eq!(next.deleted, 1);
    assert!(!held(&deployment, repo.id, "claimed").await);
}

/// A mark is the repository's own, is not moved by marking it again, is removed by a reference
/// until it is claimed, and is claimed once.
pub async fn a_mark_is_removed_by_a_reference_until_it_is_claimed<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let other = deployment.repository(&ada, "other").await;
    let marks_port = deployment.marks();
    let mut addresses = [Address::of(b"one"), Address::of(b"two")];
    addresses.sort();
    let [one, two] = addresses;

    marks_port.mark(repo.id, &[one, two], 10).await.unwrap();
    marks_port.mark(repo.id, &[two], 20).await.unwrap();
    assert_eq!(
        marks(&deployment, repo.id).await,
        vec![
            Mark {
                address: one,
                marked_at: 10,
                claimed: false,
            },
            Mark {
                address: two,
                marked_at: 10,
                claimed: false,
            },
        ]
    );
    assert!(marks(&deployment, other.id).await.is_empty());
    assert!(marks_port.claim(other.id, &[one]).await.unwrap().is_empty());

    assert!(marks_port.keep(repo.id, &[one]).await.unwrap().is_empty());
    assert_eq!(
        marks_port.claim(repo.id, &[one, two]).await.unwrap(),
        vec![two]
    );
    assert!(marks_port.claim(repo.id, &[two]).await.unwrap().is_empty());
    assert_eq!(
        marks_port.keep(repo.id, &[one, two]).await.unwrap(),
        BTreeSet::from([two])
    );
    assert_eq!(
        marks(&deployment, repo.id).await,
        vec![Mark {
            address: two,
            marked_at: 10,
            claimed: true,
        }]
    );

    marks_port.unmark(repo.id, &[two]).await.unwrap();
    assert!(marks(&deployment, repo.id).await.is_empty());
}
