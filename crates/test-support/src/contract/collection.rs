//! Collection (ADR 0083): what a sweep keeps, what it marks and when it deletes, and the marks a
//! reference removes or is refused by.

use std::collections::{BTreeMap, BTreeSet};

use app::domain::checks::check::{Command, Timeout};
use app::domain::checks::job::{CacheRef, JobResult, Outcome, Produced, ProducedFile};
use app::domain::checks::run::{
    ObjectCounts, RunOutcome, RunReport, RunSettings, RunStream, WriteBack,
};
use app::domain::ledger::changeset::Change;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::file::{File, FileKind};
use app::domain::store::path::Component;
use app::domain::store::tree::{Entry, Tree};
use app::domain::workspaces::draft::DraftId;
use app::port::driven::checks::cache_refs::CacheRefs;
use app::port::driven::checks::check_definitions::CheckDefinitions;
use app::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use app::port::driven::store::collection_marks::{CollectionMarks, Mark};
use app::port::driven::store::object_store::ObjectStore;
use app::port::driven::workspaces::draft_store::DraftStore;
use app::port::driving::checks::jobs::Jobs;
use app::port::driving::checks::runs::{Runs, StartRun};
use app::port::driving::store::upload::Acceptance;
use app::port::driving::workspaces::source_control::{Landing, ReleaseChange};
use app::port::driving::workspaces::source_control::{
    SourceControl, SourceControlError, WorkspaceError,
};
use app::use_case::environment::BackgroundEnvironment;
use app::use_case::organisation::bundle_writing::Progress;
use app::use_case::organisation::bundle_writing::Unstopped;
use app::use_case::store::collection::CollectError;
use app::use_case::store::collection::{Collect, Collected, CollectionPorts, GRACE};
use chunking::{Chunk, ChunkList, MAX_CHUNK};

use crate::contract::runner_deployment::{
    RunnerDeployment, Spec, check, definitions, land_checks_with, organisation, runner, text,
};
use crate::contract::uploads::{accepted, draft_of, upload};
use crate::contract::{Deployment, RealTime, draft, root_cache_key};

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
        holds: deployment.holds().clone(),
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
            &root_cache_key("build", "cache"),
            None,
            CacheRef {
                tree,
                changeset: repo.main().await.unwrap(),
                declared: Address::of(b"declared"),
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

/// Content a draft holds by an accepted upload, which nothing else references yet, is kept sweep
/// after sweep past the grace and is then recorded as it is; content stored with no hold is deleted
/// by the same sweeps.
pub async fn an_accepted_upload_outlives_the_grace_and_is_recorded_as_it_is<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let work = draft_of(&ada, "work");
    let uploaded = upload(&repo, &work, "accepted").await;
    let content = Address::of(b"accepted");
    assert_eq!(
        accepted(&repo, &work, uploaded, RealTime.now()).await,
        Acceptance::Accepted(content)
    );
    repo.upload("unheld").await;
    let start = start();

    assert_eq!(sweep(&deployment, repo.id, start).await.marked, 1);
    let due = sweep(&deployment, repo.id, start + GRACE_SECONDS).await;

    assert_eq!(due.deleted, 1);
    assert!(!held(&deployment, repo.id, "unheld").await);
    assert!(held(&deployment, repo.id, "accepted").await);
    let staged = deployment
        .source_control()
        .stage(
            &ada,
            repo.id,
            &draft("work"),
            "accepted.txt".parse().unwrap(),
            Change::File(regular(content)),
            Vec::new(),
        )
        .await;
    assert_eq!(staged, Ok(()));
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

// Each root of the live set (ADR 0083) on its own: an object only that root references is kept
// sweep after sweep, so that a sweep that left the root out fails the scenario.

/// Sweeps `repository` twice, a grace apart, as of [`start`], and checks that each of `contents`,
/// named in failures by itself, is still held.
async fn kept_by_two_sweeps<D: Deployment>(
    deployment: &D,
    repository: RepositoryId,
    contents: &[&[u8]],
) {
    let start = start();
    sweep(deployment, repository, start).await;
    sweep(deployment, repository, start + GRACE_SECONDS).await;
    for content in contents {
        assert!(
            deployment
                .objects()
                .exists(repository, Address::of(content))
                .await
                .unwrap(),
            "{}",
            String::from_utf8_lossy(content)
        );
    }
}

/// Puts a tree holding each `(name, entry)` and returns its address.
async fn put_tree<D: Deployment>(
    deployment: &D,
    repository: RepositoryId,
    entries: Vec<(&str, Entry)>,
) -> Address {
    let tree = Tree {
        entries: entries
            .into_iter()
            .map(|(name, entry)| (Component::new(name.as_bytes().to_vec()).unwrap(), entry))
            .collect(),
    };
    deployment
        .objects()
        .put(repository, tree.encode().unwrap())
        .await
        .unwrap()
}

/// Points `main`'s cache ref `target` at `tree`, where it records `from` as its changeset; every
/// ref this sets records the same changeset.
async fn cache_ref<D: Deployment>(
    deployment: &D,
    repository: RepositoryId,
    from: Option<Address>,
    tree: Address,
) {
    let set = deployment
        .cache_refs()
        .advance_cache_ref(
            repository,
            &root_cache_key("build", "target"),
            from,
            CacheRef {
                tree,
                changeset: Address::of(b"a changeset"),
                declared: definitions(&[check("build")])[0].declared_digest(),
            },
        )
        .await
        .unwrap();
    assert!(set);
}

/// Uploads `chunks` and puts a chunk list of them, the first as long as a chunk may be so that the
/// list is a valid one, and returns the list's address. The sweep reads only the chunks' digests.
async fn put_list<D: Deployment>(
    deployment: &D,
    repo: &crate::contract::Repo<'_, D>,
    [first, last]: [&str; 2],
) -> Address {
    let first = repo.upload(first).await;
    let last = repo.upload(last).await;
    let list = ChunkList::new(vec![
        Chunk {
            length: MAX_CHUNK,
            digest: *first.digest(),
        },
        Chunk {
            length: 1,
            digest: *last.digest(),
        },
    ])
    .unwrap();
    deployment
        .objects()
        .put(repo.id, list.encode())
        .await
        .unwrap()
}

/// A tree whose bytes a staged file holds too still has its entries read: reaching its address
/// as a file first does not leave the output file under it unreached.
pub async fn a_tree_a_file_holds_the_bytes_of_is_still_followed<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let output = repo.upload("output under the tree").await;
    let tree = put_tree(
        &deployment,
        repo.id,
        vec![("out", Entry::File(regular(output)))],
    )
    .await;
    cache_ref(&deployment, repo.id, None, tree).await;
    repo.hold_for(&ada, &draft("same-bytes"), tree).await;
    deployment
        .source_control()
        .stage(
            &ada,
            repo.id,
            &draft("same-bytes"),
            "tree-bytes".parse().unwrap(),
            Change::File(regular(tree)),
            Vec::new(),
        )
        .await
        .unwrap();

    kept_by_two_sweeps(&deployment, repo.id, &[b"output under the tree"]).await;
}

/// The chunks of a chunked file a root reaches are kept, besides its chunk list.
pub async fn the_chunks_of_a_chunked_file_are_kept<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let list = put_list(&deployment, &repo, ["first chunk", "last chunk"]).await;
    let file = File {
        chunked: true,
        kind: FileKind::Regular,
        content: list,
    };
    let tree = put_tree(&deployment, repo.id, vec![("big", Entry::File(file))]).await;
    cache_ref(&deployment, repo.id, None, tree).await;

    kept_by_two_sweeps(&deployment, repo.id, &[b"first chunk", b"last chunk"]).await;
    assert!(deployment.objects().exists(repo.id, list).await.unwrap());
}

/// A file only a proposal's changeset names, off `main`, is kept.
pub async fn a_file_only_a_proposal_names_is_kept<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("seed"), &[("a", "seed")]).await;
    repo.land(&ada, &draft("seed"), "seed").await.unwrap();
    repo.stage(&ada, &draft("fix"), &[("a", "proposed")]).await;
    deployment
        .source_control()
        .put_proposal_ref(
            &ada,
            repo.id,
            &"fix".parse().unwrap(),
            &draft("fix"),
            None,
            Landing {
                message: String::new(),
                timestamp: 0,
            },
        )
        .await
        .unwrap();
    // The workspace moves on, so only the proposal names the file.
    repo.stage(&ada, &draft("fix"), &[("a", "moved on")]).await;

    kept_by_two_sweeps(&deployment, repo.id, &[b"proposed"]).await;
}

/// A file only a release ref's changeset names, which `main` has replaced since, is kept.
pub async fn a_file_only_a_release_names_is_kept<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("one"), &[("a", "released")]).await;
    let released = repo.land(&ada, &draft("one"), "one").await.unwrap();
    let log = deployment.log();
    let green = log.read_ref(repo.id, Ref::LastGreen).await.unwrap();
    log.compare_and_swap(repo.id, Ref::LastGreen, green, released)
        .await
        .unwrap();
    deployment
        .source_control()
        .put_release_ref(
            &ada,
            repo.id,
            &"v1".parse().unwrap(),
            ReleaseChange::Create {
                target: released,
                folder: None,
            },
        )
        .await
        .unwrap();
    repo.stage(&ada, &draft("two"), &[("a", "replaced")]).await;
    repo.land(&ada, &draft("two"), "two").await.unwrap();

    kept_by_two_sweeps(&deployment, repo.id, &[b"released"]).await;
}

/// The tree of a workspace's cache ref, and the files under it, are kept.
pub async fn a_workspace_cache_ref_is_kept<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("work"), &[("a", "a")]).await;
    let workspace = deployment
        .drafts()
        .get(
            repo.id,
            &DraftId {
                principal: ada.principal().id(),
                name: draft("work"),
            },
        )
        .await
        .unwrap();
    let cached = repo.upload("cached in the workspace").await;
    let tree = put_tree(
        &deployment,
        repo.id,
        vec![("build", Entry::File(regular(cached)))],
    )
    .await;
    let created = deployment
        .cache_refs()
        .create_workspace_cache_ref(
            repo.id,
            workspace.instance,
            &"target".parse().unwrap(),
            tree,
        )
        .await
        .unwrap();
    assert!(created);

    kept_by_two_sweeps(&deployment, repo.id, &[b"cached in the workspace"]).await;
    assert!(deployment.objects().exists(repo.id, tree).await.unwrap());
}

/// A sweep that cannot read a tree a root reaches fails before it deletes anything, even an object
/// whose mark is due.
pub async fn a_tree_that_cannot_be_read_fails_the_sweep_and_deletes_nothing<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let due = repo.upload("due").await;
    deployment.marks().mark(repo.id, &[due], 0).await.unwrap();
    cache_ref(&deployment, repo.id, None, Address::of(b"a tree never put")).await;

    let swept = Collect {
        ports: &ports(&deployment),
        grace: GRACE,
        progress: &Unstopped,
    }
    .run(repo.id, start())
    .await;

    assert!(matches!(swept, Err(CollectError::Failed(_))), "{swept:?}");
    assert!(held(&deployment, repo.id, "due").await);
    assert!(!marks(&deployment, repo.id).await[0].claimed);
}

/// A sweep that cannot read a chunk list a root reaches fails before it deletes anything: the
/// chunks it names are not known, and a due one among them would go.
pub async fn a_chunk_list_that_cannot_be_read_fails_the_sweep_and_deletes_nothing<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let due = repo.upload("due").await;
    deployment.marks().mark(repo.id, &[due], 0).await.unwrap();
    let file = File {
        chunked: true,
        kind: FileKind::Regular,
        content: Address::of(b"a chunk list never put"),
    };
    let tree = put_tree(&deployment, repo.id, vec![("big", Entry::File(file))]).await;
    cache_ref(&deployment, repo.id, None, tree).await;

    let swept = Collect {
        ports: &ports(&deployment),
        grace: GRACE,
        progress: &Unstopped,
    }
    .run(repo.id, start())
    .await;

    assert!(matches!(swept, Err(CollectError::Failed(_))), "{swept:?}");
    assert!(held(&deployment, repo.id, "due").await);
    assert!(!marks(&deployment, repo.id).await[0].claimed);
}

/// A mark whose object is live again when its grace is over, as where something referenced it
/// without removing the mark, is removed and its object kept.
pub async fn a_due_mark_on_a_live_object_is_removed_and_the_object_kept<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("work"), &[("a", "live again")])
        .await;
    deployment
        .marks()
        .mark(repo.id, &[Address::of(b"live again")], 0)
        .await
        .unwrap();

    let swept = sweep(&deployment, repo.id, start()).await;

    assert_eq!(
        swept,
        Collected {
            kept: 1,
            ..Collected::default()
        }
    );
    assert!(held(&deployment, repo.id, "live again").await);
    assert!(marks(&deployment, repo.id).await.is_empty());
}

/// Counts the checks a sweep makes, and answers each as `confirm` says where it is asked anew.
struct Counting {
    calls: std::sync::Mutex<usize>,
    confirm: bool,
}

impl Counting {
    fn new(confirm: bool) -> Self {
        Self {
            calls: std::sync::Mutex::new(0),
            confirm,
        }
    }

    fn calls(&self) -> usize {
        *self
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[async_trait::async_trait]
impl Progress for Counting {
    async fn proceed(&self) -> bool {
        *self
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) += 1;
        true
    }

    async fn confirm(&self) -> bool {
        self.confirm
    }
}

/// A sweep checks its claim as it reads each tree and each chunk list, not only between pages,
/// so that a repository whose trees take longer than a lease to read is still collected.
pub async fn a_sweep_renews_its_claim_while_it_reads_the_trees<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let list = put_list(&deployment, &repo, ["first chunk", "last chunk"]).await;
    let file = File {
        chunked: true,
        kind: FileKind::Regular,
        content: list,
    };
    let inner = put_tree(&deployment, repo.id, vec![("f", Entry::File(file))]).await;
    let middle = put_tree(&deployment, repo.id, vec![("d", Entry::Directory(inner))]).await;
    let outer = put_tree(&deployment, repo.id, vec![("d", Entry::Directory(middle))]).await;
    cache_ref(&deployment, repo.id, None, outer).await;
    let counting = Counting::new(true);

    Collect {
        ports: &ports(&deployment),
        grace: GRACE,
        progress: &counting,
    }
    .run(repo.id, start())
    .await
    .unwrap();

    // One for the log's page and one for the objects' page, then one for each of the three trees
    // and the one chunk list.
    let least = 2 + 3 + 1;
    assert!(counting.calls() >= least, "{}", counting.calls());
}

/// A sweep checks its claim anew just before each batch of deletions, and one that no longer
/// holds it deletes nothing.
pub async fn a_sweep_that_lost_its_claim_deletes_nothing<D: Deployment>() {
    let deployment = D::start().await;
    let ada = deployment.caller("ada").await;
    let repo = deployment.repository(&ada, "acme").await;
    let due = repo.upload("due").await;
    deployment.marks().mark(repo.id, &[due], 0).await.unwrap();

    let swept = Collect {
        ports: &ports(&deployment),
        grace: GRACE,
        progress: &Counting::new(false),
    }
    .run(repo.id, start())
    .await;

    assert_eq!(swept, Err(CollectError::Stopped));
    assert!(held(&deployment, repo.id, "due").await);
}

// The roots the jobs and runs leave.

/// A run's start request for `make`, writing `out`.
fn run_request() -> StartRun {
    StartRun {
        command: Command::new("make").unwrap(),
        prefix: None,
        add: BTreeSet::new(),
        outputs: ["out".parse().unwrap()].into(),
    }
}

/// What a run sent, the cache tree it started with, the streams and output tree it reported and
/// the changes it made, are kept once nothing else references them: the workspace moved on, so
/// the changes were not written back, and the cache refs moved to another tree.
pub async fn what_a_run_was_sent_and_reported_is_kept<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    // `main` defines the root check `build`, whose cache a run seeds from.
    let build = [check("build")];
    let checks = text(&build);
    harness.teach(&checks, Ok(definitions(&build)));
    let file = harness.definitions().file().to_string();
    repo.stage(&ada, &draft("checks"), &[(file.as_str(), checks.as_str())])
        .await;
    repo.land(&ada, &draft("checks"), "checks").await.unwrap();
    let cached = repo.upload("cached").await;
    let tree = put_tree(&harness, repo.id, vec![("c", Entry::File(regular(cached)))]).await;
    cache_ref(&harness, repo.id, None, tree).await;
    let settings = "caches = [\"target\"]";
    harness.teach_run(
        settings,
        Ok(RunSettings {
            caches: ["target".parse().unwrap()].into(),
            labels: BTreeSet::new(),
            timeout: Timeout::new(600).unwrap(),
        }),
    );
    repo.stage(
        &ada,
        &draft("work"),
        &[("src/a", "sent"), (".codehub/run.toml", settings)],
    )
    .await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let run = harness
        .assembly()
        .runs()
        .start(&ada, repo.id, &draft("work"), run_request())
        .await
        .unwrap();
    assert_eq!(
        run.request.caches,
        BTreeMap::from([("target".parse().unwrap(), tree)])
    );
    harness.jobs().claim_run(&bot, 0).await.unwrap().unwrap();
    let stdout = repo.upload_for_job(run.id.value(), "stdout").await;
    let stderr = repo.upload_for_job(run.id.value(), "stderr").await;
    let produced = repo.upload_for_job(run.id.value(), "produced").await;
    let changed = repo.upload_for_job(run.id.value(), "changed").await;
    // The workspace moves on, so the run's changes are not written back, and `sent` is the run's
    // alone.
    repo.stage(&ada, &draft("work"), &[("src/a", "moved on")])
        .await;
    let report = RunReport {
        outcome: RunOutcome::Exited,
        exit_code: Some(0),
        stdout: Some(RunStream {
            address: stdout,
            cut: false,
        }),
        stderr: Some(RunStream {
            address: stderr,
            cut: false,
        }),
        objects: ObjectCounts::default(),
        outputs: vec![ProducedFile {
            path: "out/a".parse().unwrap(),
            file: regular(produced),
        }],
        caches: Vec::new(),
        changes: [("src/a".parse().unwrap(), Change::File(regular(changed)))].into(),
        refused: Vec::new(),
    };
    harness
        .jobs()
        .report_run(&bot, run.id, report, 1)
        .await
        .unwrap();
    let ended = harness
        .assembly()
        .runs()
        .get(&ada, repo.id, run.id)
        .await
        .unwrap();
    assert!(
        matches!(
            ended.ended().map(|result| result.write_back),
            Some(WriteBack::NotWritten { .. })
        ),
        "{ended:?}"
    );
    // `main`'s cache ref moves on, so only the run names its cache tree.
    let empty = put_tree(&harness, repo.id, Vec::new()).await;
    cache_ref(&harness, repo.id, Some(Address::of(b"a changeset")), empty).await;
    let workspace = harness
        .drafts()
        .get(
            repo.id,
            &DraftId {
                principal: ada.principal().id(),
                name: draft("work"),
            },
        )
        .await
        .unwrap();
    // The report moved the workspace's ref on to the cache the run left.
    let held = harness
        .cache_refs()
        .workspace_cache_ref(repo.id, workspace.instance, &"target".parse().unwrap())
        .await
        .unwrap();
    assert_ne!(held, Some(tree));

    kept_by_two_sweeps(
        &harness,
        repo.id,
        &[
            b"sent",
            b"cached",
            b"stdout",
            b"stderr",
            b"produced",
            b"changed",
        ],
    )
    .await;
    assert!(harness.objects().exists(repo.id, tree).await.unwrap());
}

/// What each run was sent is kept, however many runs the repository has: a store that reads the
/// runs a page at a time reads every page.
pub async fn what_every_run_was_sent_is_kept<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let settings = "caches = []";
    harness.teach_run(
        settings,
        Ok(RunSettings {
            caches: BTreeSet::new(),
            labels: BTreeSet::new(),
            timeout: Timeout::new(600).unwrap(),
        }),
    );
    runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let sent = ["first", "second", "third"];
    for content in sent {
        repo.stage(
            &ada,
            &draft("work"),
            &[("src/a", content), (".codehub/run.toml", settings)],
        )
        .await;
        harness
            .assembly()
            .runs()
            .start(&ada, repo.id, &draft("work"), run_request())
            .await
            .unwrap();
    }
    // The workspace moves on, so only the runs name what they were sent.
    repo.stage(&ada, &draft("work"), &[("src/a", "moved on")])
        .await;

    kept_by_two_sweeps(&harness, repo.id, &[b"first", b"second", b"third"]).await;
}

/// The output tree a check's job reported, and the files under it, are kept.
pub async fn a_job_s_output_tree_is_kept<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let folders: &[(&str, &[Spec])] = &[("a", &[check("build").producing(&["dist"])])];
    land_checks_with(&repo, &ada, "first", folders, &[("a/src", "1\n")]).await;
    let claimed = harness.jobs().claim(&bot, 0).await.unwrap().unwrap();
    let built = repo.upload_for_job(claimed.job.id.value(), "built").await;
    let produced = Produced {
        outputs: vec![ProducedFile {
            path: "a/dist/out".parse().unwrap(),
            file: regular(built),
        }],
        caches: Vec::new(),
    };
    let passed = JobResult {
        outcome: Outcome::Passed,
        exit_code: Some(0),
        output: b"ok".to_vec(),
    };
    harness
        .jobs()
        .report(&bot, claimed.job.id, passed, produced, 1)
        .await
        .unwrap();

    kept_by_two_sweeps(&harness, repo.id, &[b"built"]).await;
}
