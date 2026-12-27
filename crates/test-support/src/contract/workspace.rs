//! The workspace of ADR 0048, through the source-control port: opening, describing, snapshotting,
//! restoring and diffing a draft, listing a changeset's files, and landing with the description.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::contract::access::{Admin, CountsCalls};
use crate::contract::{Deployment, MAX_UPLOAD_SIZE, Repo, draft};
use crate::contract::{IDLE, sweep};
use app::domain::ledger::changeset::Change;
use app::domain::organisation::actor::Actor;
use app::domain::organisation::principal::Caller;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::file::{File, FileKind};
use app::domain::store::path::{Path, Prefix};
use app::domain::store::upload::HeldBy;
use app::domain::workspaces::diff::{ContentDiff, KindChange};
use app::domain::workspaces::draft::{ChangeStatus, Draft, DraftId, Edit, Instance, Precondition};
use app::port::driven::index::derived_data::DerivedDataError;
use app::port::driven::ledger::changeset_log::ChangesetLog;
use app::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, AuthorisationError, Decision, Resource,
};
use app::port::driven::organisation::membership::{Access, Role};
use app::port::driven::store::object_store::{GrantMethod, Holder, ObjectStore};
use app::port::driven::workspaces::draft_store::{DraftStore, DraftStoreError, IdleDraft};
use app::port::driving::organisation::AccessError;
use app::port::driving::store::file_refusal::{FileRefusal, ListError, TargetError};
use app::port::driving::workspaces::source_control::{
    Landing, ListFilesError, ListedFile, SourceControl, SourceControlError, Workspace,
    WorkspaceError,
};
use app::use_case::workspaces::source_control::{SourceControlAdapters, SourceControlService};
use chunking::{ChunkList, MAX_CHUNK};

async fn list<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    changeset: Address,
    prefix: Prefix,
) -> Result<Vec<ListedFile>, SourceControlError> {
    repo.harness
        .source_control()
        .list_files(caller, repo.id, changeset, &prefix)
        .await
}

fn path(text: &str) -> Path {
    text.parse().unwrap()
}

/// Uploads `bytes` to the repository and names them as a file of `kind`.
async fn upload<H: Deployment>(repo: &Repo<'_, H>, bytes: &[u8], kind: FileKind) -> File {
    let content = repo
        .harness
        .objects()
        .put(repo.id, bytes.to_vec())
        .await
        .unwrap();
    File {
        kind,
        chunked: false,
        content,
    }
}

/// A regular file of the text `content`, uploaded.
async fn regular<H: Deployment>(repo: &Repo<'_, H>, content: &str) -> Edit {
    Edit::Record(Change::File(
        upload(repo, content.as_bytes(), FileKind::Regular).await,
    ))
}

/// Applies `edits` to `caller`'s workspace `name` in one snapshot.
async fn snapshot<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    name: &str,
    edits: Vec<(&str, Edit)>,
) -> Result<(), SourceControlError> {
    snapshot_if(
        &repo.harness.source_control(),
        repo,
        caller,
        name,
        edits,
        Vec::new(),
    )
    .await
}

/// Applies `edits` to `caller`'s workspace `name` in one snapshot through `source_control`,
/// where every one of `preconditions` holds (ADR 0103).
async fn snapshot_if<H: Deployment>(
    source_control: &dyn SourceControl,
    repo: &Repo<'_, H>,
    caller: &Caller,
    name: &str,
    edits: Vec<(&str, Edit)>,
    preconditions: Vec<Precondition>,
) -> Result<(), SourceControlError> {
    hold_edits(repo, caller, name, &edits).await;
    source_control
        .snapshot(
            caller,
            repo.id,
            &draft(name),
            edits
                .into_iter()
                .map(|(text, edit)| (path(text), edit))
                .collect(),
            preconditions,
        )
        .await
}

/// Writes that `caller`'s draft `name` holds what `edits` record, and each chunk of a chunked
/// file whose list is stored, as the acceptance of its uploads would (ADR 0113).
async fn hold_edits<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    name: &str,
    edits: &[(&str, Edit)],
) {
    let held_by = HeldBy::Draft(DraftId {
        principal: caller.principal().id(),
        name: draft(name),
    });
    for (_, edit) in edits {
        let Edit::Record(Change::File(file)) = edit else {
            continue;
        };
        hold_file(repo, &held_by, file).await;
    }
}

/// Writes that `held_by` holds `file`'s content, and each chunk its list names, as an acceptance
/// of their uploads does (ADR 0113); a chunked file's it registers too, and has the `worker` name
/// (ADR 0126).
async fn hold_file<H: Deployment>(repo: &Repo<'_, H>, held_by: &HeldBy, file: &File) {
    repo.hold(held_by, file.content).await;
    let list = repo.harness.objects().get(repo.id, file.content).await;
    let chunks = list.ok().and_then(|list| ChunkList::decode(&list).ok());
    for chunk in chunks.iter().flat_map(ChunkList::chunks) {
        repo.hold(held_by, Address::from_digest(chunk.digest)).await;
    }
    if let (true, Some(list)) = (file.chunked, chunks) {
        repo.register(held_by, list).await;
    }
}

/// A `path` precondition: the draft holds `text` as the regular file of `content`, or holds
/// nothing there where `content` is `None`.
fn holds(text: &str, content: Option<&str>) -> Precondition {
    Precondition::Path {
        path: path(text),
        entry: content.map(|content| File {
            kind: FileKind::Regular,
            chunked: false,
            content: Address::of(content.as_bytes()),
        }),
    }
}

/// The paths `caller`'s workspace `name` changes, each with the content it holds there, or
/// `None` where it deletes the path.
async fn held<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    name: &str,
) -> Vec<(String, Option<Address>)> {
    workspace(repo, caller, name)
        .await
        .changes
        .into_iter()
        .map(|changed| (changed.path.to_string(), changed.content))
        .collect()
}

fn preconditions_failed(paths: &[&str]) -> SourceControlError {
    SourceControlError::Workspace(WorkspaceError::PreconditionsFailed(
        paths.iter().map(|text| path(text)).collect(),
    ))
}

async fn open<H: Deployment>(repo: &Repo<'_, H>, caller: &Caller, name: &str) -> Workspace {
    repo.harness
        .source_control()
        .open_workspace(caller, repo.id, &draft(name))
        .await
        .unwrap()
}

async fn workspace<H: Deployment>(repo: &Repo<'_, H>, caller: &Caller, name: &str) -> Workspace {
    repo.harness
        .source_control()
        .workspace(caller, repo.id, &draft(name))
        .await
        .unwrap()
}

/// What a workspace changes, as `(path, status)` in path order.
fn statuses(workspace: &Workspace) -> Vec<(String, ChangeStatus)> {
    workspace
        .changes
        .iter()
        .map(|changed| (changed.path.to_string(), changed.status))
        .collect()
}

/// Lands a changeset of the regular files `files` through a workspace and returns it.
async fn land_files<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    name: &str,
    files: &[(&str, &str)],
) -> Address {
    open(repo, caller, name).await;
    let mut edits = Vec::new();
    for (text, content) in files {
        edits.push((*text, regular(repo, content).await));
    }
    snapshot(repo, caller, name, edits).await.unwrap();
    repo.land(caller, &draft(name), "base").await.unwrap()
}

/// Opening a workspace again answers the base it was opened on.
pub async fn opening_a_workspace_again_answers_the_same_base<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;

    // With `main` unset the workspace has no base, and still has none once `main` is set.
    let early = open(&repo, &ada, "early").await;
    assert_eq!(early.base, None);
    assert_eq!(early.description, "");
    assert_eq!(early.changes, []);
    let first = land_files(&repo, &ada, "first", &[("a", "a1\n")]).await;
    assert_eq!(open(&repo, &ada, "early").await.base, None);

    // A workspace opened later is based on `main` as it then stands, and keeps that base.
    assert_eq!(open(&repo, &ada, "late").await.base, Some(first));
    let second = land_files(&repo, &ada, "second", &[("a", "a2\n")]).await;
    assert_ne!(first, second);
    assert_eq!(open(&repo, &ada, "late").await.base, Some(first));
    assert_eq!(workspace(&repo, &ada, "late").await.base, Some(first));

    // Control: a workspace of a name not yet opened is based on the `main` of now.
    assert_eq!(open(&repo, &ada, "newest").await.base, Some(second));
}

/// A snapshot of an add, a modify and a delete answers those three statuses.
pub async fn a_snapshot_of_an_add_a_modify_and_a_delete_answers_those_three_statuses<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land_files(
        &repo,
        &ada,
        "base",
        &[("a", "a1\n"), ("b", "b1\n"), ("keep", "k\n")],
    )
    .await;
    open(&repo, &ada, "w").await;
    let executable = upload(&repo, b"#!/bin/sh\n", FileKind::Executable).await;
    let same_as_base = regular(&repo, "k\n").await;

    snapshot(
        &repo,
        &ada,
        "w",
        vec![
            ("c", Edit::Record(Change::File(executable))),
            ("a", regular(&repo, "a2\n").await),
            ("b", Edit::Record(Change::Deletion)),
            // Neither changes what the base holds, so neither is listed.
            ("keep", same_as_base),
            ("never", Edit::Record(Change::Deletion)),
        ],
    )
    .await
    .unwrap();

    let held = workspace(&repo, &ada, "w").await;
    assert_eq!(
        statuses(&held),
        [
            ("a".to_owned(), ChangeStatus::Modified),
            ("b".to_owned(), ChangeStatus::Deleted),
            ("c".to_owned(), ChangeStatus::Added),
        ]
    );
    let kinds: Vec<FileKind> = held.changes.iter().map(|changed| changed.kind).collect();
    assert_eq!(
        kinds,
        [FileKind::Regular, FileKind::Regular, FileKind::Executable]
    );
    // A deleted path has nothing to download; the others lead to their content.
    let downloads: Vec<bool> = held
        .changes
        .iter()
        .map(|changed| changed.download.is_some())
        .collect();
    assert_eq!(downloads, [true, false, true]);
    let a_download = held.changes[0].download.as_ref().unwrap();
    assert_eq!(a_download.method, GrantMethod::Get);
    assert_eq!(
        a_download.url,
        harness
            .objects()
            .download_grant(repo.id, Address::of(b"a2\n"), Holder::Client)
            .await
            .unwrap()
            .url
    );

    // Opening the workspace again answers the same changes. Each answer signs its own grants,
    // which expire a fixed time after that, so the expiry of a grant is not compared.
    let mut again = open(&repo, &ada, "w").await;
    for (changed, before) in again.changes.iter_mut().zip(&held.changes) {
        if let (Some(download), Some(earlier)) = (&mut changed.download, &before.download) {
            download.expires_at = earlier.expires_at;
        }
    }
    assert_eq!(again, held);
}

/// A snapshot containing a path the caller may not write changes nothing.
pub async fn a_snapshot_containing_a_path_the_caller_may_not_write_changes_nothing<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let repo = harness.repository(&ada, "acme").await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    admin.grant(&bob, "src", Access::Write).await;
    open(&repo, &bob, "w").await;

    let denied = snapshot(
        &repo,
        &bob,
        "w",
        vec![
            ("src/a", regular(&repo, "a\n").await),
            ("docs/b", regular(&repo, "b\n").await),
        ],
    )
    .await;
    assert_eq!(
        denied,
        Err(SourceControlError::Access(AccessError::PathsDenied {
            access: Access::Write,
            paths: BTreeSet::from([path("docs/b")]),
        }))
    );
    assert_eq!(workspace(&repo, &bob, "w").await.changes, []);

    // Control: the permitted path alone is applied.
    snapshot(
        &repo,
        &bob,
        "w",
        vec![("src/a", regular(&repo, "a\n").await)],
    )
    .await
    .unwrap();
    assert_eq!(
        statuses(&workspace(&repo, &bob, "w").await),
        [("src/a".to_owned(), ChangeStatus::Added)]
    );
}

/// A snapshot with content that was not uploaded changes nothing.
pub async fn a_snapshot_with_content_that_was_not_uploaded_changes_nothing<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    open(&repo, &ada, "w").await;
    let missing = Address::of(b"never uploaded");
    let absent = File {
        chunked: false,
        kind: FileKind::Regular,
        content: missing,
    };

    let refused = snapshot(
        &repo,
        &ada,
        "w",
        vec![
            ("a", regular(&repo, "a\n").await),
            ("b", Edit::Record(Change::File(absent))),
        ],
    )
    .await;
    assert_eq!(
        refused,
        Err(SourceControlError::Workspace(
            WorkspaceError::ObjectMissing(missing)
        ))
    );
    assert_eq!(workspace(&repo, &ada, "w").await.changes, []);

    // Control: once uploaded, the same snapshot applies.
    let uploaded = repo.upload_for(&ada, &draft("w"), "never uploaded").await;
    assert_eq!(uploaded, missing);
    snapshot(
        &repo,
        &ada,
        "w",
        vec![
            ("a", regular(&repo, "a\n").await),
            ("b", Edit::Record(Change::File(absent))),
        ],
    )
    .await
    .unwrap();
    assert_eq!(workspace(&repo, &ada, "w").await.changes.len(), 2);
}

/// Restoring a path returns it to its base, and restoring an unchanged path is not an error.
pub async fn restoring_a_path_returns_it_to_its_base<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land_files(&repo, &ada, "base", &[("a", "a1\n"), ("b", "b1\n")]).await;
    open(&repo, &ada, "w").await;
    snapshot(
        &repo,
        &ada,
        "w",
        vec![
            ("a", regular(&repo, "a2\n").await),
            ("b", Edit::Record(Change::Deletion)),
            ("c", regular(&repo, "c\n").await),
            ("d", regular(&repo, "d\n").await),
        ],
    )
    .await
    .unwrap();
    assert_eq!(workspace(&repo, &ada, "w").await.changes.len(), 4);
    let source_control = harness.source_control();

    // A modified, a deleted and an added path each return to the base.
    for text in ["a", "b", "c"] {
        source_control
            .restore(&ada, repo.id, &draft("w"), &path(text))
            .await
            .unwrap();
    }
    assert_eq!(
        statuses(&workspace(&repo, &ada, "w").await),
        [("d".to_owned(), ChangeStatus::Added)]
    );

    // A path the workspace does not change, and one the base never held, are not errors.
    for text in ["a", "never"] {
        assert_eq!(
            source_control
                .restore(&ada, repo.id, &draft("w"), &path(text))
                .await,
            Ok(())
        );
    }

    // A restore in a snapshot does the same.
    snapshot(&repo, &ada, "w", vec![("d", Edit::Restore)])
        .await
        .unwrap();
    assert_eq!(workspace(&repo, &ada, "w").await.changes, []);
}

/// The diff shows a changed line and marks a binary path.
pub async fn the_diff_shows_a_changed_line_and_marks_a_binary_path<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let binary = upload(&repo, &[0, 1, 2], FileKind::Regular).await;
    open(&repo, &ada, "base").await;
    snapshot(
        &repo,
        &ada,
        "base",
        vec![
            ("a", regular(&repo, "one\ntwo\nthree\n").await),
            ("bin", Edit::Record(Change::File(binary))),
            ("mode", regular(&repo, "same\n").await),
        ],
    )
    .await
    .unwrap();
    repo.land(&ada, &draft("base"), "base").await.unwrap();

    open(&repo, &ada, "w").await;
    let changed_binary = upload(&repo, &[0, 9], FileKind::Regular).await;
    let executable = upload(&repo, b"same\n", FileKind::Executable).await;
    snapshot(
        &repo,
        &ada,
        "w",
        vec![
            ("a", regular(&repo, "one\n2\nthree\n").await),
            ("bin", Edit::Record(Change::File(changed_binary))),
            ("mode", Edit::Record(Change::File(executable))),
            ("new", regular(&repo, "x\n").await),
        ],
    )
    .await
    .unwrap();
    let source_control = harness.source_control();

    let diffs = source_control
        .diff(&ada, repo.id, &draft("w"), None)
        .await
        .unwrap();
    let by_path = |text: &str| {
        diffs
            .iter()
            .find(|diff| diff.path == path(text))
            .map(|diff| (diff.status, diff.diff.clone()))
    };
    assert_eq!(diffs.len(), 4);
    assert_eq!(
        by_path("a"),
        Some((
            ChangeStatus::Modified,
            ContentDiff::Lines(
                "--- a/a\n+++ b/a\n@@ -1,3 +1,3 @@\n one\n-two\n+2\n three\n".to_owned()
            )
        ))
    );
    assert_eq!(
        by_path("bin"),
        Some((ChangeStatus::Modified, ContentDiff::Binary))
    );
    assert_eq!(
        by_path("mode"),
        Some((ChangeStatus::Modified, ContentDiff::KindOnly))
    );
    assert_eq!(
        by_path("new"),
        Some((
            ChangeStatus::Added,
            ContentDiff::Lines("--- /dev/null\n+++ b/new\n@@ -1,0 +1,1 @@\n+x\n".to_owned())
        ))
    );

    // Given a path, the diff is of that path alone.
    let one = source_control
        .diff(&ada, repo.id, &draft("w"), Some(&path("a")))
        .await
        .unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].path, path("a"));
}

/// The file listing returns every file the caller may read and omits the rest.
pub async fn the_file_listing_returns_every_file_the_caller_may_read_and_omits_the_rest<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let repo = harness.repository(&ada, "acme").await;
    let landed = land_files(
        &repo,
        &ada,
        "base",
        &[
            ("src/a", "a\n"),
            ("src/deep/c", "c\n"),
            ("docs/d", "d\n"),
            ("e", "e\n"),
        ],
    )
    .await;
    let source_control = harness.source_control();
    let paths = |files: &[ListedFile]| {
        files
            .iter()
            .map(|file| file.path.to_string())
            .collect::<Vec<_>>()
    };

    let all = list(&repo, &ada, landed, Prefix::whole()).await.unwrap();
    assert_eq!(paths(&all), ["docs/d", "e", "src/a", "src/deep/c"]);
    let a = all.iter().find(|file| file.path == path("src/a")).unwrap();
    assert_eq!(a.kind, FileKind::Regular);
    assert_eq!(a.content, Address::of(b"a\n"));
    assert_eq!(a.download.method, GrantMethod::Get);
    assert_eq!(
        a.download.url,
        harness
            .objects()
            .download_grant(repo.id, a.content, Holder::Client)
            .await
            .unwrap()
            .url
    );

    // A prefix keeps whole components, and a prefix naming a file lists that file.
    let src = list(&repo, &ada, landed, Prefix::from(path("src")))
        .await
        .unwrap();
    assert_eq!(paths(&src), ["src/a", "src/deep/c"]);
    let none = list(&repo, &ada, landed, Prefix::from(path("sr")))
        .await
        .unwrap();
    assert_eq!(paths(&none), Vec::<String>::new());
    let file = list(&repo, &ada, landed, Prefix::from(path("src/a")))
        .await
        .unwrap();
    assert_eq!(paths(&file), ["src/a"]);

    // An unknown changeset is not found.
    let unknown = Address::of(b"no such changeset");
    assert_eq!(
        source_control
            .list_files(&ada, repo.id, unknown, &Prefix::whole())
            .await,
        Err(SourceControlError::ListFiles(ListFilesError::Derived(
            DerivedDataError::NotFound(unknown)
        )))
    );

    // A file bob may not read is left out of the listing rather than refusing it.
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    admin.grant(&bob, "src", Access::Read).await;
    let root = list(&repo, &bob, landed, Prefix::whole()).await.unwrap();
    assert_eq!(paths(&root), ["src/a", "src/deep/c"]);

    // Nothing readable under a prefix answers as a prefix holding no file does.
    let unreadable = list(&repo, &bob, landed, Prefix::from(path("docs"))).await;
    assert_eq!(unreadable, Ok(Vec::new()));
    assert_eq!(
        list(&repo, &bob, landed, Prefix::from(path("sr"))).await,
        unreadable
    );
}

/// A decision port whose single decisions come from `inner` and whose decisions on many resources
/// fail, as an unreachable decision point does.
struct FailsMany {
    inner: Arc<dyn AuthorisationDecision>,
}

#[async_trait::async_trait]
impl AuthorisationDecision for FailsMany {
    async fn decide(
        &self,
        subject: &Caller,
        action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        self.inner.decide(subject, action, resource).await
    }

    async fn decide_all(
        &self,
        _subject: &Caller,
        _action: Action,
        _resources: &[Resource],
    ) -> Result<Vec<Decision>, AuthorisationError> {
        Err(AuthorisationError::Backend("unreachable".to_owned()))
    }
}

/// Source control over `harness` that asks `authorisation` for its decisions.
fn deciding_by<H: Deployment>(
    harness: &H,
    authorisation: Arc<dyn AuthorisationDecision>,
) -> SourceControlService {
    SourceControlService::new(
        SourceControlAdapters {
            objects: harness.objects().clone(),
            incoming: harness.objects().clone(),
            holds: harness.holds().clone(),
            log: harness.log().clone(),
            derived: harness.derived().clone(),
            commits: harness.commits().clone(),
            landings: harness.landings(),
            drafts: harness.drafts().clone(),
            cache_refs: harness.cache_refs().clone(),
            queue: harness.queue().clone(),
            releases: harness.releases().clone(),
            directory: harness.directory().clone(),
            authorisation,
            definitions: harness.definitions().clone(),
        },
        MAX_UPLOAD_SIZE,
    )
}

/// A decision that cannot be made fails the listing, and nothing is listed.
pub async fn a_listing_fails_where_its_decision_cannot_be_made<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let landed = land_files(&repo, &ada, "base", &[("a", "a\n")]).await;
    let source_control = deciding_by(
        &harness,
        Arc::new(FailsMany {
            inner: harness.authorisation().clone(),
        }),
    );

    assert_eq!(
        source_control
            .list_files(&ada, repo.id, landed, &Prefix::whole())
            .await,
        Err(SourceControlError::Access(AccessError::Authorisation(
            AuthorisationError::Backend("unreachable".to_owned())
        )))
    );
    // Control: the same listing with a working decision port answers the file.
    let listed = list(&repo, &ada, landed, Prefix::whole()).await.unwrap();
    assert_eq!(listed.len(), 1);
}

/// A listing asks the decision port once for all its paths.
pub async fn a_listing_of_many_paths_asks_the_decision_port_once<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let landed = land_files(
        &repo,
        &ada,
        "base",
        &[("a", "a\n"), ("b/c", "c\n"), ("b/d", "d\n")],
    )
    .await;
    let counted = Arc::new(CountsCalls {
        inner: harness.authorisation().clone(),
        many: AtomicU32::new(0),
        single_paths: AtomicU32::new(0),
    });
    let source_control = deciding_by(
        &harness,
        Arc::clone(&counted) as Arc<dyn AuthorisationDecision>,
    );

    let listed = source_control
        .list_files(&ada, repo.id, landed, &Prefix::whole())
        .await
        .unwrap();

    assert_eq!(listed.len(), 3);
    assert_eq!(counted.many.load(Ordering::SeqCst), 1);
    assert_eq!(counted.single_paths.load(Ordering::SeqCst), 0);
}

/// A landing without a message lands with the workspace's description.
pub async fn a_landing_without_a_message_lands_with_the_description<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let source_control = harness.source_control();
    let message_of = |id: Address| {
        let log = harness.log();
        let repository = repo.id;
        async move { log.get(repository, id).await.unwrap().message }
    };

    // No message: the description is the message.
    open(&repo, &ada, "described").await;
    source_control
        .describe(&ada, repo.id, &draft("described"), "Add a".to_owned())
        .await
        .unwrap();
    snapshot(
        &repo,
        &ada,
        "described",
        vec![("a", regular(&repo, "a\n").await)],
    )
    .await
    .unwrap();
    assert_eq!(
        workspace(&repo, &ada, "described").await.description,
        "Add a"
    );
    let landed = repo.land(&ada, &draft("described"), "").await.unwrap();
    assert_eq!(message_of(landed).await, "Add a");

    // A message wins over the description.
    open(&repo, &ada, "both").await;
    source_control
        .describe(&ada, repo.id, &draft("both"), "ignored".to_owned())
        .await
        .unwrap();
    snapshot(
        &repo,
        &ada,
        "both",
        vec![("b", regular(&repo, "b\n").await)],
    )
    .await
    .unwrap();
    let landed = repo.land(&ada, &draft("both"), "explicit").await.unwrap();
    assert_eq!(message_of(landed).await, "explicit");

    // A draft staged without opening a workspace has an empty description.
    repo.stage(&ada, &draft("staged"), &[("c", "c\n")]).await;
    assert_eq!(workspace(&repo, &ada, "staged").await.description, "");
    let landed = repo.land(&ada, &draft("staged"), "").await.unwrap();
    assert_eq!(message_of(landed).await, "");
}

/// A workspace that does not exist is not found by any operation that needs one.
pub async fn a_missing_workspace_is_not_found_by_every_operation_that_needs_one<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let source_control = harness.source_control();
    let name = draft("nope");
    let not_found = || {
        SourceControlError::Workspace(WorkspaceError::Drafts(DraftStoreError::NotFound(DraftId {
            principal: ada.principal().id(),
            name: name.clone(),
        })))
    };

    assert_eq!(
        source_control.workspace(&ada, repo.id, &name).await.err(),
        Some(not_found())
    );
    assert_eq!(
        source_control
            .describe(&ada, repo.id, &name, "d".to_owned())
            .await,
        Err(not_found())
    );
    assert_eq!(
        snapshot(&repo, &ada, "nope", vec![("a", Edit::Restore)]).await,
        Err(not_found())
    );
    assert_eq!(
        source_control
            .restore(&ada, repo.id, &name, &path("a"))
            .await,
        Err(not_found())
    );
    assert_eq!(
        source_control.diff(&ada, repo.id, &name, None).await.err(),
        Some(not_found())
    );

    // Control: opening creates it, and each operation then answers.
    open(&repo, &ada, "nope").await;
    assert!(source_control.workspace(&ada, repo.id, &name).await.is_ok());
    assert_eq!(
        source_control
            .describe(&ada, repo.id, &name, "d".to_owned())
            .await,
        Ok(())
    );
    assert!(
        source_control
            .diff(&ada, repo.id, &name, None)
            .await
            .is_ok()
    );
}

/// A caller who may not write the repository opens and describes no workspace, and one who may
/// not read a path a workspace changes does not read it.
pub async fn a_workspace_is_opened_by_a_writer_and_read_by_a_reader_of_its_paths<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let repo = harness.repository(&ada, "acme").await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    admin.grant(&bob, "", Access::Read).await;
    let source_control = harness.source_control();

    assert_eq!(
        source_control
            .open_workspace(&bob, repo.id, &draft("w"))
            .await
            .err(),
        Some(SourceControlError::Access(AccessError::Denied(
            Action::Write
        )))
    );

    // Control: with write on a prefix, bob opens and changes a workspace.
    admin.grant(&bob, "src", Access::Write).await;
    open(&repo, &bob, "w").await;
    snapshot(
        &repo,
        &bob,
        "w",
        vec![("src/a", regular(&repo, "a\n").await)],
    )
    .await
    .unwrap();
    assert_eq!(workspace(&repo, &bob, "w").await.changes.len(), 1);
    assert_eq!(
        source_control
            .describe(&bob, repo.id, &draft("w"), "d".to_owned())
            .await,
        Ok(())
    );

    // Once bob has no access at all to the path, reading the workspace is refused.
    admin.ungrant(&bob, "", Access::Read).await;
    admin.ungrant(&bob, "src", Access::Write).await;
    admin.grant(&bob, "docs", Access::Write).await;
    assert_eq!(
        source_control
            .workspace(&bob, repo.id, &draft("w"))
            .await
            .err(),
        Some(SourceControlError::Access(AccessError::PathsDenied {
            access: Access::Read,
            paths: BTreeSet::from([path("src/a")]),
        }))
    );
}

/// A kind change is marked whatever the content does, and an added or deleted empty file has a
/// diff of its own.
pub async fn a_kind_change_is_marked_whatever_the_content_does<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land_files(
        &repo,
        &ada,
        "base",
        &[
            ("both", "x\n"),
            ("kind", "k\n"),
            ("plain", "p\n"),
            ("gone", ""),
        ],
    )
    .await;
    open(&repo, &ada, "w").await;
    let both = upload(&repo, b"y\n", FileKind::Executable).await;
    let kind = upload(&repo, b"k\n", FileKind::Executable).await;
    snapshot(
        &repo,
        &ada,
        "w",
        vec![
            ("both", Edit::Record(Change::File(both))),
            ("kind", Edit::Record(Change::File(kind))),
            ("plain", regular(&repo, "q\n").await),
            ("empty", regular(&repo, "").await),
            ("gone", Edit::Record(Change::Deletion)),
        ],
    )
    .await
    .unwrap();

    let diffs = harness
        .source_control()
        .diff(&ada, repo.id, &draft("w"), None)
        .await
        .unwrap();
    let find = |text: &str| diffs.iter().find(|diff| diff.path == path(text)).unwrap();
    let change = Some(KindChange {
        before: FileKind::Regular,
        after: FileKind::Executable,
    });

    // The content changed too: the line diff and the kind change are both there.
    let both = find("both");
    assert!(matches!(&both.diff, ContentDiff::Lines(text) if text.contains("-x\n+y\n")));
    assert_eq!(both.kind_change, change);
    // Only the kind changed.
    assert_eq!(find("kind").diff, ContentDiff::KindOnly);
    assert_eq!(find("kind").kind_change, change);
    // Control: a content change alone reports no kind change.
    assert!(matches!(find("plain").diff, ContentDiff::Lines(_)));
    assert_eq!(find("plain").kind_change, None);

    // An empty file added or deleted still has its header.
    assert_eq!(
        find("empty").diff,
        ContentDiff::Lines("--- /dev/null\n+++ b/empty\n".to_owned())
    );
    assert_eq!(
        find("gone").diff,
        ContentDiff::Lines("--- a/gone\n+++ /dev/null\n".to_owned())
    );
    assert_eq!(find("empty").kind_change, None);
}

/// The version grows by one on a snapshot, a put and a restore, and neither on describing nor on
/// a snapshot that is refused.
pub async fn the_version_grows_on_snapshot_put_and_restore_and_not_on_describe<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let source_control = harness.source_control();

    assert_eq!(open(&repo, &ada, "w").await.version, 0);
    snapshot(&repo, &ada, "w", vec![("a", regular(&repo, "a\n").await)])
        .await
        .unwrap();
    assert_eq!(workspace(&repo, &ada, "w").await.version, 1);

    repo.stage(&ada, &draft("w"), &[("b", "b\n")]).await;
    assert_eq!(workspace(&repo, &ada, "w").await.version, 2);

    source_control
        .restore(&ada, repo.id, &draft("w"), &path("a"))
        .await
        .unwrap();
    assert_eq!(workspace(&repo, &ada, "w").await.version, 3);

    // Control: describing records no change, and a refused snapshot records nothing.
    source_control
        .describe(&ada, repo.id, &draft("w"), "d".to_owned())
        .await
        .unwrap();
    let absent = File {
        chunked: false,
        kind: FileKind::Regular,
        content: Address::of(b"never uploaded"),
    };
    snapshot(
        &repo,
        &ada,
        "w",
        vec![("c", Edit::Record(Change::File(absent)))],
    )
    .await
    .unwrap_err();
    assert_eq!(workspace(&repo, &ada, "w").await.version, 3);
    // Opening it again answers the version it holds.
    assert_eq!(open(&repo, &ada, "w").await.version, 3);
}

/// The draft store records only at the version expected: a record at a stale version is refused and
/// records nothing.
pub async fn a_record_at_a_stale_version_is_refused_and_records_nothing<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let id = DraftId {
        principal: ada.principal().id(),
        name: draft("w"),
    };
    let drafts = harness.drafts();
    let instance = open(&repo, &ada, "w").await.instance;
    let edits = |content: Address| {
        BTreeMap::from([(
            path("a"),
            Edit::Record(Change::File(File {
                chunked: false,
                kind: FileKind::Regular,
                content,
            })),
        )])
    };
    let first = repo.upload("first\n").await;
    let second = repo.upload("second\n").await;

    // The workspace moves from version 0 to 1, so a record expecting 0 is stale.
    drafts
        .record(repo.id, &id, instance, 0, edits(first))
        .await
        .unwrap();
    assert_eq!(
        drafts
            .record(repo.id, &id, instance, 0, edits(second))
            .await,
        Err(DraftStoreError::Moved { current: 1 })
    );
    let held = drafts.get(repo.id, &id).await.unwrap();
    assert_eq!(held.version, 1);
    assert_eq!(
        held.changes.values().copied().collect::<Vec<_>>(),
        [Change::File(File {
            chunked: false,
            kind: FileKind::Regular,
            content: first
        })]
    );

    // Control: a record at the version held applies and raises it.
    drafts
        .record(repo.id, &id, instance, 1, edits(second))
        .await
        .unwrap();
    let held = drafts.get(repo.id, &id).await.unwrap();
    assert_eq!(held.version, 2);
    assert_eq!(
        held.changes.values().copied().collect::<Vec<_>>(),
        [Change::File(File {
            chunked: false,
            kind: FileKind::Regular,
            content: second
        })]
    );
}

/// The draft store records only into the instance expected: after a landing and a reopening that
/// reach the same version, a record of the closed instance is refused and records nothing.
pub async fn a_record_into_a_closed_instance_is_refused_though_the_version_matches<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let id = DraftId {
        principal: ada.principal().id(),
        name: draft("w"),
    };
    let drafts = harness.drafts();
    let first = open(&repo, &ada, "w").await.instance;
    snapshot(&repo, &ada, "w", vec![("a", regular(&repo, "a\n").await)])
        .await
        .unwrap();
    repo.land(&ada, &draft("w"), "a").await.unwrap();
    let second = open(&repo, &ada, "w").await;
    assert_eq!((second.version, second.instance == first), (0, false));

    let content = repo.upload("late\n").await;
    let edits = BTreeMap::from([(
        path("a"),
        Edit::Record(Change::File(File {
            chunked: false,
            kind: FileKind::Regular,
            content,
        })),
    )]);
    assert_eq!(
        drafts.record(repo.id, &id, first, 0, edits.clone()).await,
        Err(DraftStoreError::NotFound(id.clone()))
    );
    let held = drafts.get(repo.id, &id).await.unwrap();
    assert_eq!((held.version, held.changes.len()), (0, 0));
    // Control: the open instance takes the same record.
    drafts
        .record(repo.id, &id, second.instance, 0, edits)
        .await
        .unwrap();
    assert_eq!(drafts.get(repo.id, &id).await.unwrap().version, 1);
}

/// Landing closes a workspace's instance, and opening the name again starts a new one at version
/// 0; another workspace's instance is its own.
pub async fn landing_closes_the_instance_and_reopening_starts_a_new_one_at_version_zero<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;

    let first = open(&repo, &ada, "w").await;
    let other = open(&repo, &ada, "other").await;
    snapshot(&repo, &ada, "w", vec![("a", regular(&repo, "a\n").await)])
        .await
        .unwrap();
    let held = workspace(&repo, &ada, "w").await;
    assert_eq!((held.instance, held.version), (first.instance, 1));
    assert_ne!(first.instance, other.instance);

    repo.land(&ada, &draft("w"), "a").await.unwrap();
    let reopened = open(&repo, &ada, "w").await;
    assert_eq!(reopened.version, 0);
    assert_ne!(reopened.instance, first.instance);
    assert_ne!(reopened.instance, other.instance);
    // Control: the other workspace kept its instance.
    assert_eq!(open(&repo, &ada, "other").await.instance, other.instance);
}

/// A draft store that records `edits` into the draft right after the first read of it, as a
/// writer that commits between a landing's read and its removal does.
struct RecordsAfterFirstGet<D> {
    inner: Arc<D>,
    edits: BTreeMap<Path, Edit>,
    fired: AtomicBool,
}

#[async_trait::async_trait]
impl<D: DraftStore + 'static> DraftStore for RecordsAfterFirstGet<D> {
    async fn open(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
        base: Option<Address>,
        actor: Option<&Actor>,
    ) -> Result<Draft, DraftStoreError> {
        self.inner.open(repository, draft, base, actor).await
    }

    async fn describe(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
        description: String,
    ) -> Result<(), DraftStoreError> {
        self.inner.describe(repository, draft, description).await
    }

    async fn record(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
        instance: Instance,
        expected: u64,
        edits: BTreeMap<Path, Edit>,
    ) -> Result<(), DraftStoreError> {
        self.inner
            .record(repository, draft, instance, expected, edits)
            .await
    }

    async fn get(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
    ) -> Result<Draft, DraftStoreError> {
        let read = self.inner.get(repository, draft).await?;
        if !self.fired.swap(true, Ordering::SeqCst) {
            self.inner
                .record(
                    repository,
                    draft,
                    read.instance,
                    read.version,
                    self.edits.clone(),
                )
                .await?;
        }
        Ok(read)
    }

    async fn remove(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
        instance: Instance,
        expected: u64,
    ) -> Result<(), DraftStoreError> {
        self.inner
            .remove(repository, draft, instance, expected)
            .await
    }

    async fn idle(&self, before: i64) -> Result<Vec<IdleDraft>, DraftStoreError> {
        self.inner.idle(before).await
    }

    async fn staged(&self, repository: RepositoryId) -> Result<Vec<File>, DraftStoreError> {
        self.inner.staged(repository).await
    }
}

/// A draft store that records `edits` into `draft` right after listing the idle drafts, as a
/// writer that commits between a sweep's read and its close does.
struct RecordsAfterIdle<D> {
    inner: Arc<D>,
    draft: DraftId,
    edits: BTreeMap<Path, Edit>,
}

#[async_trait::async_trait]
impl<D: DraftStore + 'static> DraftStore for RecordsAfterIdle<D> {
    async fn open(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
        base: Option<Address>,
        actor: Option<&Actor>,
    ) -> Result<Draft, DraftStoreError> {
        self.inner.open(repository, draft, base, actor).await
    }

    async fn describe(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
        description: String,
    ) -> Result<(), DraftStoreError> {
        self.inner.describe(repository, draft, description).await
    }

    async fn record(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
        instance: Instance,
        expected: u64,
        edits: BTreeMap<Path, Edit>,
    ) -> Result<(), DraftStoreError> {
        self.inner
            .record(repository, draft, instance, expected, edits)
            .await
    }

    async fn get(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
    ) -> Result<Draft, DraftStoreError> {
        self.inner.get(repository, draft).await
    }

    async fn remove(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
        instance: Instance,
        expected: u64,
    ) -> Result<(), DraftStoreError> {
        self.inner
            .remove(repository, draft, instance, expected)
            .await
    }

    async fn idle(&self, before: i64) -> Result<Vec<IdleDraft>, DraftStoreError> {
        let found = self.inner.idle(before).await?;
        for idle in &found {
            if idle.draft == self.draft {
                self.inner
                    .record(
                        idle.repository,
                        &idle.draft,
                        idle.instance,
                        idle.version,
                        self.edits.clone(),
                    )
                    .await?;
            }
        }
        Ok(found)
    }

    async fn staged(&self, repository: RepositoryId) -> Result<Vec<File>, DraftStoreError> {
        self.inner.staged(repository).await
    }
}

/// Discarding at the version held closes the instance, and opening the name again starts a new
/// one at version 0.
pub async fn discarding_at_the_version_held_closes_the_instance<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let first = open(&repo, &ada, "w").await.instance;
    snapshot(&repo, &ada, "w", vec![("a", regular(&repo, "a\n").await)])
        .await
        .unwrap();

    harness
        .source_control()
        .discard(&ada, repo.id, &draft("w"), 1)
        .await
        .unwrap();

    assert!(
        harness
            .source_control()
            .workspace(&ada, repo.id, &draft("w"))
            .await
            .is_err()
    );
    let reopened = open(&repo, &ada, "w").await;
    assert_eq!((reopened.version, reopened.instance == first), (0, false));
    assert!(reopened.changes.is_empty());
}

/// Discarding at another version than the one held is answered as moved, and keeps the workspace.
pub async fn discarding_at_a_stale_version_is_answered_as_moved<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    open(&repo, &ada, "w").await;
    snapshot(&repo, &ada, "w", vec![("a", regular(&repo, "a\n").await)])
        .await
        .unwrap();
    let held = workspace(&repo, &ada, "w").await;

    let discarded = harness
        .source_control()
        .discard(&ada, repo.id, &draft("w"), 0)
        .await;

    assert_eq!(
        discarded,
        Err(SourceControlError::Workspace(WorkspaceError::Drafts(
            DraftStoreError::Moved { current: 1 }
        )))
    );
    let after = workspace(&repo, &ada, "w").await;
    assert_eq!((after.instance, after.version), (held.instance, 1));
}

/// A sweep closes a workspace only once nothing has been recorded into it for the idle time.
pub async fn expiry_closes_a_workspace_once_it_has_been_idle<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    open(&repo, &ada, "w").await;
    let recorded = workspace(&repo, &ada, "w").await.recorded_at;
    let idle = i64::try_from(IDLE.as_secs()).unwrap();
    let mut expiring = harness.assembly();
    expiring.idle_expiry = Some(IDLE);
    let read = expiring
        .source_control()
        .workspace(&ada, repo.id, &draft("w"))
        .await
        .unwrap();
    assert_eq!(read.expires_at, Some(recorded + idle));
    // Control: a deployment that expires nothing answers no expiry.
    assert_eq!(workspace(&repo, &ada, "w").await.expires_at, None);

    sweep(&harness, harness.drafts().clone(), recorded + idle - 1).await;
    // Control: not idle long enough yet.
    open(&repo, &ada, "w").await;
    assert!(
        harness
            .source_control()
            .workspace(&ada, repo.id, &draft("w"))
            .await
            .is_ok()
    );

    sweep(&harness, harness.drafts().clone(), recorded + idle + 1).await;

    assert!(
        harness
            .source_control()
            .workspace(&ada, repo.id, &draft("w"))
            .await
            .is_err()
    );
}

/// A workspace recorded into between a sweep's read and its close stays.
pub async fn expiry_spares_a_workspace_recorded_into_during_the_sweep<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    open(&repo, &ada, "w").await;
    open(&repo, &ada, "other").await;
    let recorded = workspace(&repo, &ada, "other").await.recorded_at;
    let drafts = Arc::new(RecordsAfterIdle {
        inner: harness.drafts().clone(),
        draft: DraftId {
            principal: ada.principal().id(),
            name: draft("w"),
        },
        edits: BTreeMap::from([(path("late"), regular(&repo, "late\n").await)]),
    });

    let idle = i64::try_from(IDLE.as_secs()).unwrap();
    sweep(&harness, drafts, recorded + idle + 1).await;

    assert_eq!(workspace(&repo, &ada, "w").await.version, 1);
    // Control: the sweep closed the workspace nothing was recorded into.
    assert!(
        harness
            .source_control()
            .workspace(&ada, repo.id, &draft("other"))
            .await
            .is_err()
    );
}

/// The paths of the files of `changeset`, in path order.
async fn listed_paths<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    changeset: Address,
) -> Vec<String> {
    list(repo, caller, changeset, Prefix::whole())
        .await
        .unwrap()
        .into_iter()
        .map(|file| file.path.to_string())
        .collect()
}

/// A record committed between a landing's read of the draft and its removal is not lost: the
/// landing lands what it read, the draft keeps the record in the same instance, and the next
/// landing lands it.
pub async fn a_record_between_the_landing_read_and_the_removal_is_kept<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let id = DraftId {
        principal: ada.principal().id(),
        name: draft("w"),
    };
    let opened = open(&repo, &ada, "w").await;
    snapshot(&repo, &ada, "w", vec![("a", regular(&repo, "a\n").await)])
        .await
        .unwrap();

    let assembly = harness.assembly();
    let racing = SourceControlService::new(
        SourceControlAdapters {
            objects: assembly.objects,
            incoming: assembly.incoming,
            holds: assembly.holds,
            log: assembly.log,
            derived: assembly.derived,
            commits: assembly.commits,
            landings: assembly.landings,
            drafts: Arc::new(RecordsAfterFirstGet {
                inner: harness.drafts().clone(),
                edits: BTreeMap::from([(path("late"), regular(&repo, "late\n").await)]),
                fired: AtomicBool::new(false),
            }),
            definitions: assembly.definitions.clone(),
            cache_refs: assembly.cache_refs,
            queue: assembly.queue,
            releases: assembly.releases,
            directory: assembly.directory,
            authorisation: assembly.authorisation,
        },
        assembly.max_upload_size,
    );
    let landing = Landing {
        message: "a".to_owned(),
        timestamp: 0,
    };
    let landed = racing
        .land(&ada, repo.id, &draft("w"), landing, None)
        .await
        .unwrap()
        .changeset;

    // Setup: the interleaved record reached the draft, in the instance the landing read.
    let held = harness.drafts().get(repo.id, &id).await.unwrap();
    assert_eq!((held.instance, held.version), (opened.instance, 2));
    let held_paths: Vec<_> = held.changes.keys().map(ToString::to_string).collect();
    assert_eq!(held_paths, ["a", "late"]);
    // The landing took what it read, and nothing of the record.
    assert_eq!(listed_paths(&repo, &ada, landed).await, ["a"]);

    // The next landing of the draft lands the record and closes the instance.
    let next = repo.land(&ada, &draft("w"), "late").await.unwrap();
    assert_eq!(listed_paths(&repo, &ada, next).await, ["a", "late"]);
    assert_eq!(
        harness.drafts().get(repo.id, &id).await,
        Err(DraftStoreError::NotFound(id))
    );
}

/// The draft store removes only the instance and version expected: a removal at a stale version
/// is refused and the draft stays, and a removal of another instance finds nothing.
pub async fn a_removal_at_a_stale_version_or_instance_is_refused_and_keeps_the_draft<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let id = DraftId {
        principal: ada.principal().id(),
        name: draft("w"),
    };
    let drafts = harness.drafts();
    let opened = open(&repo, &ada, "w").await;
    snapshot(&repo, &ada, "w", vec![("a", regular(&repo, "a\n").await)])
        .await
        .unwrap();

    assert_eq!(
        drafts.remove(repo.id, &id, opened.instance, 0).await,
        Err(DraftStoreError::Moved { current: 1 })
    );
    assert_eq!(
        drafts
            .remove(repo.id, &id, Instance::new(opened.instance.get() + 1), 1)
            .await,
        Err(DraftStoreError::NotFound(id.clone()))
    );
    assert_eq!(drafts.get(repo.id, &id).await.unwrap().version, 1);
    // Control: the instance and version held remove the draft.
    drafts
        .remove(repo.id, &id, opened.instance, 1)
        .await
        .unwrap();
    assert_eq!(
        drafts.get(repo.id, &id).await,
        Err(DraftStoreError::NotFound(id))
    );
}

/// A snapshot takes a chunked file whose list is valid and whose chunks are all stored, and
/// refuses a whole blob above 8 MiB, an invalid list and a list naming a chunk that is not there.
pub async fn a_snapshot_takes_only_content_stored_as_the_chunking_rules_say<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    open(&repo, &ada, "large").await;
    let refused = async |file: File| {
        let edits = vec![("big", Edit::Record(Change::File(file)))];
        match snapshot(&repo, &ada, "large", edits).await {
            Err(SourceControlError::Workspace(error)) => error,
            other => panic!("the snapshot was not refused: {other:?}"),
        }
    };
    let chunked = |content: Address| File {
        kind: FileKind::Regular,
        chunked: true,
        content,
    };

    let bytes = vec![0; MAX_CHUNK as usize + 1];
    let whole = upload(&repo, &bytes, FileKind::Regular).await;
    assert_eq!(
        refused(whole).await,
        WorkspaceError::FileRefused(whole.content, FileRefusal::WholeTooLarge)
    );

    let junk = upload(&repo, b"not a list", FileKind::Regular)
        .await
        .content;
    assert_eq!(
        refused(chunked(junk)).await,
        WorkspaceError::FileRefused(junk, FileRefusal::InvalidList(ListError::Malformed))
    );

    let list = ChunkList::of(bytes.as_slice()).unwrap();
    let content = upload(&repo, &list.encode(), FileKind::Regular)
        .await
        .content;
    let missing = list.chunks().first().unwrap().digest;
    assert_eq!(
        refused(chunked(content)).await,
        WorkspaceError::ObjectMissing(Address::from_digest(missing))
    );

    for (offset, chunk) in list.placed() {
        let from = usize::try_from(offset).unwrap();
        let to = from + chunk.length as usize;
        upload(&repo, &bytes[from..to], FileKind::Regular).await;
    }
    let mut chunks = list.chunks().to_vec();
    let last = chunks.last_mut().unwrap();
    last.length += 1;
    let short = Address::from_digest(last.digest);
    let overstated = ChunkList::new(chunks).unwrap().encode();
    let overstated = upload(&repo, &overstated, FileKind::Regular).await.content;
    assert_eq!(
        refused(chunked(overstated)).await,
        WorkspaceError::FileRefused(overstated, FileRefusal::ChunkLengthMismatch(short))
    );
    let edits = vec![("big", Edit::Record(Change::File(chunked(content))))];
    snapshot(&repo, &ada, "large", edits).await.unwrap();
}

/// A symbolic link is recorded only where its target is stored whole and, resolved from the
/// link's directory, keeps inside the repository; the workspace then holds it as a link
/// (ADR 0107).
pub async fn a_snapshot_takes_a_symlink_only_where_its_target_keeps_inside_the_repository<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    open(&repo, &ada, "links").await;
    let refused = async |file: File| {
        let edits = vec![("lib/up", Edit::Record(Change::File(file)))];
        match snapshot(&repo, &ada, "links", edits).await {
            Err(SourceControlError::Workspace(error)) => error,
            other => panic!("the snapshot was not refused: {other:?}"),
        }
    };

    for (target, error) in [
        (&b"../../etc"[..], TargetError::Escapes),
        (b"/etc/passwd", TargetError::Absolute),
        (b"./b", TargetError::NotNormal),
    ] {
        let link = upload(&repo, target, FileKind::Symlink).await;
        assert_eq!(
            refused(link).await,
            WorkspaceError::FileRefused(link.content, FileRefusal::SymlinkTarget(error)),
            "{target:?}"
        );
    }
    let inside = upload(&repo, b"../b", FileKind::Symlink).await;
    let chunked = File {
        chunked: true,
        ..inside
    };
    assert_eq!(
        refused(chunked).await,
        WorkspaceError::FileRefused(inside.content, FileRefusal::ChunkedSymlink)
    );
    assert!(workspace(&repo, &ada, "links").await.changes.is_empty());

    // The control: a target one level up from `lib/` stays inside, and is recorded as a link.
    let edits = vec![("lib/up", Edit::Record(Change::File(inside)))];
    snapshot(&repo, &ada, "links", edits).await.unwrap();
    let changes = workspace(&repo, &ada, "links").await.changes;
    let kinds: Vec<_> = changes
        .iter()
        .map(|changed| (changed.path.to_string(), changed.kind, changed.content))
        .collect();
    assert_eq!(
        kinds,
        [("lib/up".to_owned(), FileKind::Symlink, Some(inside.content))]
    );
}

/// A snapshot whose preconditions hold is applied; one whose preconditions no longer hold applies
/// nothing and names every path whose precondition failed, at once (ADR 0103). A precondition
/// reads the draft's change where it has one and the base's file otherwise.
pub async fn a_snapshot_applies_only_where_its_preconditions_hold_and_names_every_failed_path<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land_files(&repo, &ada, "base", &[("a", "a1\n"), ("b", "b1\n")]).await;
    open(&repo, &ada, "w").await;

    // The draft does not change a, so a precondition on it reads the base's file.
    snapshot_if(
        &harness.source_control(),
        &repo,
        &ada,
        "w",
        vec![("a", regular(&repo, "a2\n").await)],
        vec![holds("a", Some("a1\n"))],
    )
    .await
    .unwrap();
    assert_eq!(
        held(&repo, &ada, "w").await,
        [("a".to_owned(), Some(Address::of(b"a2\n")))]
    );

    // a now holds the draft's change, b holds another file than stated, and c holds nothing as
    // stated: both failures are named, and nothing is recorded.
    let refused = snapshot_if(
        &harness.source_control(),
        &repo,
        &ada,
        "w",
        vec![
            ("a", regular(&repo, "a3\n").await),
            ("b", Edit::Record(Change::Deletion)),
        ],
        vec![
            holds("a", Some("a1\n")),
            holds("b", Some("other\n")),
            holds("c", None),
        ],
    )
    .await;
    assert_eq!(refused, Err(preconditions_failed(&["a", "b"])));
    assert_eq!(
        held(&repo, &ada, "w").await,
        [("a".to_owned(), Some(Address::of(b"a2\n")))]
    );

    // Control: the same snapshot, its preconditions stating what the draft holds, applies.
    snapshot_if(
        &harness.source_control(),
        &repo,
        &ada,
        "w",
        vec![
            ("a", regular(&repo, "a3\n").await),
            ("b", Edit::Record(Change::Deletion)),
        ],
        vec![
            holds("a", Some("a2\n")),
            holds("b", Some("b1\n")),
            holds("c", None),
        ],
    )
    .await
    .unwrap();
    assert_eq!(
        held(&repo, &ada, "w").await,
        [
            ("a".to_owned(), Some(Address::of(b"a3\n"))),
            ("b".to_owned(), None),
        ]
    );
}

/// A path the draft deletes holds nothing, so a precondition with no entry holds there and one
/// naming the base's file does not (ADR 0103).
pub async fn a_precondition_reads_a_path_the_draft_deletes_as_holding_nothing<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land_files(&repo, &ada, "base", &[("a", "a1\n")]).await;
    open(&repo, &ada, "w").await;
    snapshot(
        &repo,
        &ada,
        "w",
        vec![("a", Edit::Record(Change::Deletion))],
    )
    .await
    .unwrap();

    let refused = snapshot_if(
        &harness.source_control(),
        &repo,
        &ada,
        "w",
        vec![("a", regular(&repo, "back\n").await)],
        vec![holds("a", Some("a1\n"))],
    )
    .await;
    assert_eq!(refused, Err(preconditions_failed(&["a"])));
    assert_eq!(held(&repo, &ada, "w").await, [("a".to_owned(), None)]);

    // Control: stating that the draft holds nothing at a lets the write through.
    snapshot_if(
        &harness.source_control(),
        &repo,
        &ada,
        "w",
        vec![("a", regular(&repo, "back\n").await)],
        vec![holds("a", None)],
    )
    .await
    .unwrap();
    assert_eq!(
        held(&repo, &ada, "w").await,
        [("a".to_owned(), Some(Address::of(b"back\n")))]
    );
}

/// A stage that opens its draft checks its precondition against the base it opened on, and a
/// later stage whose precondition names that base's file, after the draft changed the path, is
/// refused and records nothing (ADR 0103).
pub async fn a_stage_with_a_precondition_is_recorded_only_where_it_holds<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land_files(&repo, &ada, "base", &[("a", "a1\n")]).await;
    let stage = |content: &'static str, precondition: Precondition| {
        let repo = &repo;
        let ada = &ada;
        async move {
            let file = upload(repo, content.as_bytes(), FileKind::Regular).await;
            let held_by = HeldBy::Draft(DraftId {
                principal: ada.principal().id(),
                name: draft("s"),
            });
            hold_file(repo, &held_by, &file).await;
            repo.harness
                .source_control()
                .stage(
                    ada,
                    repo.id,
                    &draft("s"),
                    path("a"),
                    Change::File(file),
                    vec![precondition],
                )
                .await
        }
    };

    stage("a2\n", holds("a", Some("a1\n"))).await.unwrap();
    assert_eq!(
        held(&repo, &ada, "s").await,
        [("a".to_owned(), Some(Address::of(b"a2\n")))]
    );

    let refused = stage("a3\n", holds("a", Some("a1\n"))).await;
    assert_eq!(refused, Err(preconditions_failed(&["a"])));
    assert_eq!(
        held(&repo, &ada, "s").await,
        [("a".to_owned(), Some(Address::of(b"a2\n")))]
    );

    // Control: a precondition naming what the draft holds lets the stage through.
    stage("a3\n", holds("a", Some("a2\n"))).await.unwrap();
    assert_eq!(
        held(&repo, &ada, "s").await,
        [("a".to_owned(), Some(Address::of(b"a3\n")))]
    );
}

/// A precondition on a path the caller may not read is refused as reading that path is, so it
/// tells nothing the caller could not read, and records nothing (ADR 0103).
pub async fn a_precondition_on_a_path_the_caller_may_not_read_is_refused_as_a_read<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let repo = harness.repository(&ada, "acme").await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    admin.grant(&bob, "src", Access::Write).await;
    open(&repo, &bob, "w").await;

    let refused = snapshot_if(
        &harness.source_control(),
        &repo,
        &bob,
        "w",
        vec![("src/a", regular(&repo, "a\n").await)],
        vec![holds("secret/b", None)],
    )
    .await;
    assert_eq!(
        refused,
        Err(SourceControlError::Access(AccessError::PathsDenied {
            access: Access::Read,
            paths: BTreeSet::from([path("secret/b")]),
        }))
    );
    assert_eq!(workspace(&repo, &bob, "w").await.changes, []);

    // Control: the same precondition on a path the caller may read lets the snapshot through.
    snapshot_if(
        &harness.source_control(),
        &repo,
        &bob,
        "w",
        vec![("src/a", regular(&repo, "a\n").await)],
        vec![holds("src/b", None)],
    )
    .await
    .unwrap();
    assert_eq!(
        statuses(&workspace(&repo, &bob, "w").await),
        [("src/a".to_owned(), ChangeStatus::Added)]
    );
}

/// A record that moves the draft between the read a precondition was checked against and the
/// compare-and-swap makes the write read the draft again and check again; where the precondition
/// no longer holds, nothing of the write is recorded (ADR 0103).
pub async fn a_precondition_is_checked_again_after_another_record_moves_the_draft<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land_files(&repo, &ada, "base", &[("a", "a1\n")]).await;
    open(&repo, &ada, "w").await;

    let racing = |edits: BTreeMap<Path, Edit>| {
        let assembly = harness.assembly();
        SourceControlService::new(
            SourceControlAdapters {
                objects: assembly.objects,
                incoming: assembly.incoming,
                holds: assembly.holds,
                log: assembly.log,
                derived: assembly.derived,
                commits: assembly.commits,
                landings: assembly.landings,
                drafts: Arc::new(RecordsAfterFirstGet {
                    inner: harness.drafts().clone(),
                    edits,
                    fired: AtomicBool::new(false),
                }),
                definitions: assembly.definitions.clone(),
                cache_refs: assembly.cache_refs,
                queue: assembly.queue,
                directory: assembly.directory,
                authorisation: assembly.authorisation,
                releases: assembly.releases,
            },
            assembly.max_upload_size,
        )
    };

    // Another record changes a after the write reads the draft and before it records.
    let interleaved = racing(BTreeMap::from([(
        path("a"),
        regular(&repo, "theirs\n").await,
    )]));
    let refused = snapshot_if(
        &interleaved,
        &repo,
        &ada,
        "w",
        vec![("b", regular(&repo, "mine\n").await)],
        vec![holds("a", Some("a1\n"))],
    )
    .await;
    assert_eq!(refused, Err(preconditions_failed(&["a"])));
    assert_eq!(
        held(&repo, &ada, "w").await,
        [("a".to_owned(), Some(Address::of(b"theirs\n")))]
    );

    // Control: where the other record changes another path, the write reads again, its
    // precondition still holds, and both are recorded.
    let elsewhere = racing(BTreeMap::from([(path("c"), regular(&repo, "c\n").await)]));
    snapshot_if(
        &elsewhere,
        &repo,
        &ada,
        "w",
        vec![("b", regular(&repo, "mine\n").await)],
        vec![holds("a", Some("theirs\n"))],
    )
    .await
    .unwrap();
    assert_eq!(
        held(&repo, &ada, "w").await,
        [
            ("a".to_owned(), Some(Address::of(b"theirs\n"))),
            ("b".to_owned(), Some(Address::of(b"mine\n"))),
            ("c".to_owned(), Some(Address::of(b"c\n"))),
        ]
    );
}
