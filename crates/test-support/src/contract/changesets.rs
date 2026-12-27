//! Browsing a repository's changesets: one changeset, a page of a first-parent history, a folder's
//! entries with the changeset that last changed each, and what a changeset changed, as a reader
//! of the whole repository and as one of part of it is shown them (ADR 0064, ADR 0112).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::contract::merged::merged;
use crate::contract::runner_deployment::{
    RunnerDeployment, check, land_checks, land_checks_in, organisation,
};
use crate::contract::{Deployment, Repo, draft, runner_deployment};
use app::domain::checks::job::{JobResult, Outcome, Produced};
use app::domain::checks::summary::{ChecksState, ChecksSummary};
use app::domain::index::browsing::{ChangesetInfo, EntryKind, FolderEntry, WALK_LIMIT};
use app::domain::ledger::changeset::{Change, Changeset};
use app::domain::organisation::principal::Caller;
use app::domain::store::address::Address;
use app::domain::store::ancestry::Skip;
use app::domain::store::derivation::{DerivationError, derive};
use app::domain::store::file::{File, FileKind};
use app::domain::store::path::{Path, Prefix};
use app::domain::store::tree::{DeriveError, Trees};
use app::domain::workspaces::diff::ContentDiff;
use app::domain::workspaces::draft::ChangeStatus;
use app::port::driven::index::derived_data::DerivedData;
use app::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use app::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, AuthorisationError, Decision, Resource,
};
use app::port::driven::organisation::membership::{Access, Role};
use app::port::driven::store::commits::{Commits, NewCommit};
use app::port::driven::store::object_store::ObjectStore;
use app::port::driving::checks::Checks;
use app::port::driving::checks::jobs::Jobs;
use app::port::driving::organisation::AccessError;
use app::port::driving::organisation::members::Members;
use app::port::driving::workspaces::source_control::{
    ChangesetDiff, FileDiff, LineCounts, MAX_DIFF_FILES, ReadFileError, SourceControl,
    SourceControlError,
};
use app::use_case::organisation::administration::Administration;
use app::use_case::organisation::members::{MembersAdapters, MembersService};
use app::use_case::workspaces::source_control::{SourceControlAdapters, SourceControlService};
use chunking::{Chunk, ChunkList, MAX_CHUNK};

fn path(text: &str) -> Path {
    text.parse().unwrap()
}

fn prefix(text: &str) -> Prefix {
    if text.is_empty() {
        Prefix::whole()
    } else {
        Prefix::from(path(text))
    }
}

fn regular(content: Address) -> Change {
    Change::File(File {
        chunked: false,
        kind: FileKind::Regular,
        content,
    })
}

/// Appends to the log a changeset of `parents` by `author` at `timestamp` whose message is
/// `message` and that makes `changes`, with its trees derived as a landing derives them, and
/// returns it. Merges, chunked files and bots' author texts are made this way, which a landing of
/// the harness does not make.
pub(crate) async fn commit<H: Deployment>(
    repo: &Repo<'_, H>,
    parents: &[Address],
    author: &str,
    message: &str,
    changes: BTreeMap<Path, Change>,
) -> Address {
    let changeset = Changeset {
        parents: parents.to_vec(),
        author: author.to_owned(),
        timestamp: 100,
        message: message.to_owned(),
        changes,
    };
    let derived = repo.harness.derived();
    let mut roots = Vec::new();
    for parent in parents {
        roots.push(derived.root(repo.id, *parent).await.unwrap());
    }
    let mut known = BTreeMap::new();
    let step = loop {
        match derive(&Trees { known: &known }, &changeset, &roots) {
            Ok(step) => break step,
            Err(DerivationError::Step(DeriveError::MissingTree(address))) => {
                known.insert(address, derived.tree(repo.id, address).await.unwrap());
            }
            Err(error) => panic!("the trees of the changeset do not derive: {error}"),
        }
    };
    let skip = match parents.first() {
        None => Skip::ROOT,
        Some(parent) => {
            let of_parent = derived.skip(repo.id, *parent).await.unwrap().unwrap();
            let jumped = match of_parent.jump {
                Some(jump) => derived.skip(repo.id, jump.changeset).await.unwrap(),
                None => None,
            };
            Skip::child(*parent, &of_parent, jumped.as_ref())
        }
    };
    let commit = NewCommit {
        encoding: changeset.encode().unwrap(),
        root: step.value,
        folders: step.objects,
        skip,
        adds: Vec::new(),
    };
    repo.harness
        .commits()
        .write(repo.id, &commit)
        .await
        .unwrap();
    commit.id()
}

/// Stages `files` in `caller`'s draft `message` and lands it with that message.
async fn land<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    message: &str,
    files: &[(&str, &str)],
) -> Address {
    let name = draft(&message.replace(' ', "-"));
    repo.stage(caller, &name, files).await;
    repo.land(caller, &name, message).await.unwrap()
}

/// Makes `name` a member of `acme` holding `read` on each of `prefixes` of its repository `app`,
/// as `admin` grants it, and returns its caller.
async fn reader<H: Deployment>(
    harness: &H,
    admin: &Caller,
    name: &str,
    prefixes: &[&str],
) -> Caller {
    let caller = harness.caller(name).await;
    let members = MembersService::new(
        MembersAdapters {
            directory: harness.directory().clone(),
            authorisation: harness.authorisation().clone(),
            membership: harness.membership().clone(),
            principals: harness.principals().clone(),
        },
        Administration::BuiltIn,
    );
    let acme = "acme".parse().unwrap();
    members
        .add_member(admin, &acme, caller.principal().id(), Role::Member)
        .await
        .unwrap();
    for granted in prefixes {
        members
            .add_grant(
                admin,
                &acme,
                caller.principal().id(),
                &"app".parse().unwrap(),
                prefix(granted),
                Access::Read,
            )
            .await
            .unwrap();
    }
    caller
}

/// The messages of `infos`, `-` for one told without its message.
fn messages(infos: &[ChangesetInfo]) -> Vec<String> {
    infos
        .iter()
        .map(|info| {
            info.about
                .as_ref()
                .map_or_else(|| "-".to_owned(), |about| about.message.clone())
        })
        .collect()
}

/// Each entry of `entries` as its name, its kind and the message of its last change, `-` for none.
fn listed(entries: &[FolderEntry]) -> Vec<(String, EntryKind, String)> {
    entries
        .iter()
        .map(|entry| {
            (
                String::from_utf8(entry.name.as_bytes().to_vec()).unwrap(),
                entry.kind,
                entry
                    .last
                    .as_ref()
                    .map_or_else(|| "-".to_owned(), |last| last.about.message.clone()),
            )
        })
        .collect()
}

async fn folder<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    at: Address,
    under: &str,
) -> Vec<(String, EntryKind, String)> {
    let entries = repo
        .harness
        .source_control()
        .folder(caller, repo.id, at, &prefix(under))
        .await
        .unwrap();
    listed(&entries)
}

async fn diff<H: Deployment>(
    repo: &Repo<'_, H>,
    caller: &Caller,
    at: Address,
    base: Option<Address>,
    only: Option<&str>,
) -> ChangesetDiff {
    repo.harness
        .source_control()
        .changeset_diff(caller, repo.id, at, base, only.map(path).as_ref())
        .await
        .unwrap()
}

/// Each file of `diff` as its path, its status and its counts.
fn files(diff: &ChangesetDiff) -> Vec<(String, ChangeStatus, Option<LineCounts>)> {
    diff.files
        .iter()
        .map(|file| (file.path.to_string(), file.status, file.lines))
        .collect()
}

const fn counts(added: u64, removed: u64) -> Option<LineCounts> {
    Some(LineCounts { added, removed })
}

const FOLDER: EntryKind = EntryKind::Folder;
const REGULAR: EntryKind = EntryKind::File(FileKind::Regular);

/// A changeset is answered with its parents and who made it, when and why; a bot's author text
/// names the bot apart, and the owner's own names none.
pub async fn a_changeset_is_answered_with_its_parents_author_time_message_and_bot<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let first = land(&repo, &ada, "first", &[("a", "1\n")]).await;
    let content = repo.upload("2\n").await;
    let by_bot = commit(
        &repo,
        &[first],
        "https://id.test ada (bot grn:acme/iam/bot/b)",
        "by the bot",
        BTreeMap::from([(path("a"), regular(content))]),
    )
    .await;
    let source_control = harness.source_control();

    let bot = source_control
        .changeset(&ada, repo.id, by_bot)
        .await
        .unwrap();
    assert_eq!(bot.id, by_bot);
    assert_eq!(bot.parents, [first]);
    let about = bot.about.unwrap();
    assert_eq!(about.author, "https://id.test ada (bot grn:acme/iam/bot/b)");
    assert_eq!(about.actor.as_deref(), Some("grn:acme/iam/bot/b"));
    assert_eq!(about.timestamp, 100);
    assert_eq!(about.message, "by the bot");

    let own = source_control
        .changeset(&ada, repo.id, first)
        .await
        .unwrap();
    assert!(own.parents.is_empty());
    let about = own.about.unwrap();
    assert_eq!(about.author, "https://id.test ada");
    assert_eq!(about.actor, None);
    assert_eq!(about.message, "first");

    // An address the log does not hold is no changeset.
    assert!(
        source_control
            .changeset(&ada, repo.id, Address::of(b"nothing"))
            .await
            .is_err()
    );
}

/// A page of history starts at `main`, follows first parents newest first and says where the
/// next starts, which the last page does not; with `main` unset it is empty.
pub async fn a_history_page_follows_first_parents_from_main_and_goes_on_from_next<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let source_control = harness.source_control();
    let empty = source_control
        .changesets(&ada, repo.id, None, &Prefix::whole(), 2)
        .await
        .unwrap();
    assert!(empty.changesets.is_empty());
    assert_eq!(empty.next, None);

    let mut landed = Vec::new();
    for message in ["1", "2", "3", "4", "5"] {
        landed.push(land(&repo, &ada, message, &[("a", message)]).await);
    }
    let first = source_control
        .changesets(&ada, repo.id, None, &Prefix::whole(), 2)
        .await
        .unwrap();
    assert_eq!(messages(&first.changesets), ["5", "4"]);
    assert_eq!(first.next, Some(landed[2]));
    let second = source_control
        .changesets(&ada, repo.id, first.next, &Prefix::whole(), 2)
        .await
        .unwrap();
    assert_eq!(messages(&second.changesets), ["3", "2"]);
    let last = source_control
        .changesets(&ada, repo.id, second.next, &Prefix::whole(), 2)
        .await
        .unwrap();
    assert_eq!(messages(&last.changesets), ["1"]);
    assert_eq!(last.next, None);
    assert_eq!(last.changesets[0].id, landed[0]);
}

/// A history through a merge follows its first parent alone.
pub async fn a_history_through_a_merge_follows_first_parents<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let history = merged(&repo, 20, 30).await;

    let page = harness
        .source_control()
        .changesets(&ada, repo.id, Some(history.merge), &Prefix::whole(), 10)
        .await
        .unwrap();
    assert_eq!(
        page.changesets
            .iter()
            .map(|info| info.id)
            .collect::<Vec<_>>(),
        [history.merge, history.left, history.base]
    );
    assert_eq!(page.changesets[0].parents, [history.left, history.right]);
}

/// A history filtered by a path lists the changesets that change it or a path under it, and a
/// prefix that only shares its first letters does not match.
pub async fn a_history_filtered_by_a_path_lists_the_changesets_that_change_at_or_under_it<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land(&repo, &ada, "both", &[("src/a", "1"), ("docs/a", "1")]).await;
    land(&repo, &ada, "src", &[("src/b", "1")]).await;
    land(&repo, &ada, "srcx", &[("srcx/a", "1")]).await;
    land(&repo, &ada, "docs", &[("docs/a", "2")]).await;
    let page = |under: &'static str| {
        let source_control = harness.source_control();
        let ada = &ada;
        let repo = &repo;
        async move {
            source_control
                .changesets(ada, repo.id, None, &prefix(under), 10)
                .await
                .unwrap()
        }
    };

    assert_eq!(messages(&page("src").await.changesets), ["src", "both"]);
    assert_eq!(messages(&page("src/b").await.changesets), ["src"]);
    assert_eq!(messages(&page("docs").await.changesets), ["docs", "both"]);
    assert!(page("nothing").await.changesets.is_empty());
    assert_eq!(
        messages(&page("").await.changesets),
        ["docs", "srcx", "src", "both"]
    );
}

/// A folder lists its entries in name order, each a folder or a file of its mode, with the
/// newest changeset that changed it or a path under it; a path that names a file or nothing has
/// no entries.
pub async fn a_folder_lists_its_entries_with_the_changeset_that_last_changed_each<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    land(
        &repo,
        &ada,
        "one",
        &[("README", "r"), ("src/a", "1"), ("src/lib/b", "1")],
    )
    .await;
    land(&repo, &ada, "two", &[("src/a", "2")]).await;
    let three = land(&repo, &ada, "three", &[("docs/x", "1")]).await;
    let script = repo.upload("#!/bin/sh\n").await;
    let four = commit(
        &repo,
        &[three],
        "https://id.test ada",
        "four",
        BTreeMap::from([(
            path("src/run"),
            Change::File(File {
                chunked: false,
                kind: FileKind::Executable,
                content: script,
            }),
        )]),
    )
    .await;

    assert_eq!(
        folder(&repo, &ada, three, "").await,
        [
            ("README".to_owned(), REGULAR, "one".to_owned()),
            ("docs".to_owned(), FOLDER, "three".to_owned()),
            ("src".to_owned(), FOLDER, "two".to_owned()),
        ]
    );
    assert_eq!(
        folder(&repo, &ada, four, "src").await,
        [
            ("a".to_owned(), REGULAR, "two".to_owned()),
            ("lib".to_owned(), FOLDER, "one".to_owned()),
            (
                "run".to_owned(),
                EntryKind::File(FileKind::Executable),
                "four".to_owned()
            ),
        ]
    );
    let entries = harness
        .source_control()
        .folder(&ada, repo.id, four, &prefix("src"))
        .await
        .unwrap();
    assert_eq!(entries[2].last.as_ref().unwrap().changeset, four);
    assert!(folder(&repo, &ada, three, "README").await.is_empty());
    assert!(folder(&repo, &ada, three, "nothing").await.is_empty());
    assert!(folder(&repo, &ada, three, "src/a/deeper").await.is_empty());
}

/// A reader of part of a repository is shown no entry, changeset text, history, difference or
/// count of what it may not read: a folder it may not read is shown where a file under it may be
/// read, a last change and a history count only the paths it may read, and a changeset that
/// changes none of them is told without who made it, when or why. Who may read everything is shown
/// it all.
pub async fn a_partial_reader_learns_nothing_of_the_paths_it_may_not_read<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let one = land(
        &repo,
        &ada,
        "one",
        &[
            ("open/a", "1\n"),
            ("secret/s", "1\n"),
            ("mixed/ok", "1\n"),
            ("mixed/hidden", "1\n"),
        ],
    )
    .await;
    let two = land(&repo, &ada, "secret change", &[("secret/s", "2\n")]).await;
    let three = land(&repo, &ada, "hidden change", &[("mixed/hidden", "2\n")]).await;
    let bea = reader(&harness, &ada, "bea", &["open", "mixed/ok"]).await;
    let source_control = harness.source_control();

    assert_eq!(
        folder(&repo, &bea, three, "").await,
        [
            ("mixed".to_owned(), FOLDER, "one".to_owned()),
            ("open".to_owned(), FOLDER, "one".to_owned()),
        ]
    );
    assert_eq!(
        folder(&repo, &bea, three, "mixed").await,
        [("ok".to_owned(), REGULAR, "one".to_owned())]
    );
    assert!(folder(&repo, &bea, three, "secret").await.is_empty());

    let page = source_control
        .changesets(&bea, repo.id, None, &Prefix::whole(), 10)
        .await
        .unwrap();
    assert_eq!(messages(&page.changesets), ["one"]);
    let under_secret = source_control
        .changesets(&bea, repo.id, None, &prefix("secret"), 10)
        .await
        .unwrap();
    assert!(under_secret.changesets.is_empty());
    let hidden = source_control.changeset(&bea, repo.id, two).await.unwrap();
    assert_eq!(hidden.about, None);
    assert_eq!(hidden.parents, [one]);

    assert!(diff(&repo, &bea, three, None, None).await.files.is_empty());
    assert!(
        diff(&repo, &bea, one, None, Some("secret/s"))
            .await
            .files
            .is_empty()
    );
    assert_eq!(
        files(&diff(&repo, &bea, one, None, None).await),
        [
            ("mixed/ok".to_owned(), ChangeStatus::Added, counts(1, 0)),
            ("open/a".to_owned(), ChangeStatus::Added, counts(1, 0)),
        ]
    );

    // The control: the owner, who may read everything, is shown all of it.
    assert_eq!(
        folder(&repo, &ada, three, "").await,
        [
            ("mixed".to_owned(), FOLDER, "hidden change".to_owned()),
            ("open".to_owned(), FOLDER, "one".to_owned()),
            ("secret".to_owned(), FOLDER, "secret change".to_owned()),
        ]
    );
    let all = source_control
        .changesets(&ada, repo.id, None, &Prefix::whole(), 10)
        .await
        .unwrap();
    assert_eq!(
        messages(&all.changesets),
        ["hidden change", "secret change", "one"]
    );
    assert_eq!(diff(&repo, &ada, one, None, None).await.files.len(), 4);
}

/// A first changeset differs from nothing, each of its files added with its lines counted.
pub async fn a_first_changeset_differs_from_nothing<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let one = land(&repo, &ada, "one", &[("a", "1\n2\n"), ("b/c", "x\n")]).await;

    let diff = diff(&repo, &ada, one, None, None).await;
    assert_eq!(diff.base, None);
    assert_eq!(
        files(&diff),
        [
            ("a".to_owned(), ChangeStatus::Added, counts(2, 0)),
            ("b/c".to_owned(), ChangeStatus::Added, counts(1, 0)),
        ]
    );
    assert_eq!(
        diff.files[0].diff,
        Some(ContentDiff::Lines(
            "--- /dev/null\n+++ b/a\n@@ -1,0 +1,2 @@\n+1\n+2\n".to_owned()
        ))
    );
}

/// A changeset differs from its first parent by default and from the base it is given otherwise;
/// a path narrows it to that file, and a moved file is a deletion and an addition.
pub async fn a_changeset_differs_from_its_first_parent_or_the_base_given<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let one = land(&repo, &ada, "one", &[("a", "1\n2\n3\n"), ("old/f", "x\n")]).await;
    let two = land(&repo, &ada, "two", &[("a", "1\ntwo\n3\n")]).await;
    let moved = repo.upload("x\n").await;
    let three = commit(
        &repo,
        &[two],
        "https://id.test ada",
        "move",
        BTreeMap::from([
            (path("old/f"), Change::Deletion),
            (path("new/f"), regular(moved)),
        ]),
    )
    .await;

    let from_parent = diff(&repo, &ada, two, None, None).await;
    assert_eq!(from_parent.base, Some(one));
    assert_eq!(
        files(&from_parent),
        [("a".to_owned(), ChangeStatus::Modified, counts(1, 1))]
    );
    assert_eq!(
        files(&diff(&repo, &ada, three, None, None).await),
        [
            ("new/f".to_owned(), ChangeStatus::Added, counts(1, 0)),
            ("old/f".to_owned(), ChangeStatus::Deleted, counts(0, 1)),
        ]
    );
    let from_one = diff(&repo, &ada, three, Some(one), None).await;
    assert_eq!(from_one.base, Some(one));
    assert_eq!(
        files(&from_one),
        [
            ("a".to_owned(), ChangeStatus::Modified, counts(1, 1)),
            ("new/f".to_owned(), ChangeStatus::Added, counts(1, 0)),
            ("old/f".to_owned(), ChangeStatus::Deleted, counts(0, 1)),
        ]
    );
    assert_eq!(
        files(&diff(&repo, &ada, three, Some(one), Some("a")).await),
        [("a".to_owned(), ChangeStatus::Modified, counts(1, 1))]
    );
}

/// A merge differs from its first parent: what the second side brought shows as changed.
pub async fn a_merge_differs_from_its_first_parent<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let base = commit(
        &repo,
        &[],
        "base",
        "base",
        BTreeMap::from([(path("f"), regular(repo.upload("a\nb\n").await))]),
    )
    .await;
    let left = commit(
        &repo,
        &[base],
        "left",
        "left",
        BTreeMap::from([(path("f"), regular(repo.upload("A\nb\n").await))]),
    )
    .await;
    let right = commit(
        &repo,
        &[base],
        "right",
        "right",
        BTreeMap::from([(path("g"), regular(repo.upload("g\n").await))]),
    )
    .await;
    let merge = commit(
        &repo,
        &[left, right],
        "merge",
        "merge",
        BTreeMap::from([(path("g"), regular(repo.upload("g\n").await))]),
    )
    .await;

    let diff = diff(&repo, &ada, merge, None, None).await;
    assert_eq!(diff.base, Some(left));
    assert_eq!(
        files(&diff),
        [("g".to_owned(), ChangeStatus::Added, counts(1, 0))]
    );
}

/// A binary file and a file kept as chunks differ as binary with no line counts, the chunked one
/// without its bytes being read, and a change of mode alone differs in kind with none counted.
pub async fn binary_large_and_mode_changes_are_marked_and_not_counted<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let one = land(&repo, &ada, "one", &[("bin", "a\0b"), ("tool", "echo\n")]).await;
    let tool = repo.upload("echo\n").await;
    let two = commit(
        &repo,
        &[one],
        "https://id.test ada",
        "two",
        BTreeMap::from([
            (
                path("big"),
                Change::File(File {
                    chunked: true,
                    kind: FileKind::Regular,
                    // The store holds no such chunk list: a chunked side is never read.
                    content: Address::of(b"a chunk list the store does not hold"),
                }),
            ),
            (
                path("tool"),
                Change::File(File {
                    chunked: false,
                    kind: FileKind::Executable,
                    content: tool,
                }),
            ),
        ]),
    )
    .await;

    let first = diff(&repo, &ada, one, None, Some("bin")).await;
    assert_eq!(first.files[0].diff, Some(ContentDiff::Binary));
    assert_eq!(first.files[0].lines, None);
    let second = diff(&repo, &ada, two, None, None).await;
    let by_path: BTreeMap<String, &FileDiff> = second
        .files
        .iter()
        .map(|file| (file.path.to_string(), file))
        .collect();
    assert_eq!(by_path["big"].diff, Some(ContentDiff::Binary));
    assert_eq!(by_path["big"].lines, None);
    assert_eq!(by_path["tool"].diff, Some(ContentDiff::KindOnly));
    assert_eq!(by_path["tool"].lines, counts(0, 0));
    assert!(by_path["tool"].kind_change.is_some());
}

/// Beyond the most files a difference answers whole, each file is answered by its path and status
/// with no content read, and asking for one path answers it whole.
pub async fn a_difference_of_too_many_files_reads_no_content<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let names: Vec<String> = (0..=MAX_DIFF_FILES).map(|n| format!("f/{n:04}")).collect();
    // Content the store does not hold, so an answer that read any of it would fail.
    let absent = Address::of(b"never uploaded");
    let changes = names
        .iter()
        .map(|name| (path(name), regular(absent)))
        .collect();
    let wide = commit(&repo, &[], "https://id.test ada", "wide", changes).await;

    let listed = diff(&repo, &ada, wide, None, None).await;
    assert_eq!(listed.files.len(), MAX_DIFF_FILES + 1);
    assert!(
        listed
            .files
            .iter()
            .all(|file| file.status == ChangeStatus::Added
                && file.diff.is_none()
                && file.lines.is_none()
                && file.kind_change.is_none())
    );
    // The control: asking for one of them reads it, and fails.
    let one = harness
        .source_control()
        .changeset_diff(&ada, repo.id, wide, None, Some(&path("f/0007")))
        .await;
    assert!(one.is_err(), "{one:?}");
}

/// The files counted against the most a difference answers whole are those the caller may read.
pub async fn a_difference_counts_only_the_files_the_caller_may_read<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let content = repo.upload("x\n").await;
    let mut changes: BTreeMap<Path, Change> = (0..MAX_DIFF_FILES)
        .map(|n| (path(&format!("f/{n:04}")), regular(content)))
        .collect();
    changes.insert(path("g/hidden"), regular(content));
    let wide = commit(&repo, &[], "https://id.test ada", "wide", changes).await;
    let bea = reader(&harness, &ada, "bea", &["f"]).await;

    let readable = diff(&repo, &bea, wide, None, None).await;
    assert_eq!(readable.files.len(), MAX_DIFF_FILES);
    assert!(readable.files.iter().all(|file| file.diff.is_some()));
    assert!(readable.files.iter().all(|file| file.lines == counts(1, 0)));
    // The control: one more file readable, and no content is answered.
    let all = diff(&repo, &ada, wide, None, None).await;
    assert_eq!(all.files.len(), MAX_DIFF_FILES + 1);
    assert!(all.files.iter().all(|file| file.diff.is_none()));
    let one = diff(&repo, &ada, wide, None, Some("f/0007")).await;
    assert!(matches!(one.files[0].diff, Some(ContentDiff::Lines(_))));
}

/// Beyond the most bytes of difference, each file's difference is left out and its counts kept.
pub async fn a_difference_of_too_many_bytes_answers_only_its_counts<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let lines = 300_000;
    let content = repo.upload(&"x\n".repeat(lines)).await;
    let under = commit(
        &repo,
        &[],
        "https://id.test ada",
        "under",
        BTreeMap::from([(path("a"), regular(content))]),
    )
    .await;
    let over = commit(
        &repo,
        &[],
        "https://id.test ada",
        "over",
        BTreeMap::from([(path("a"), regular(content)), (path("b"), regular(content))]),
    )
    .await;
    let added = counts(u64::try_from(lines).unwrap(), 0);

    let counted = diff(&repo, &ada, over, None, None).await;
    assert_eq!(counted.files.len(), 2);
    assert!(counted.files.iter().all(|file| file.diff.is_none()));
    assert!(counted.files.iter().all(|file| file.lines == added));
    // The control: one of them alone is within the bytes, and is answered whole.
    let whole = diff(&repo, &ada, under, None, None).await;
    assert!(whole.files[0].diff.is_some());
}

/// Source control over `harness` that asks `decision` about what the built-in decision is asked.
fn deciding<H: Deployment>(harness: &H, denied: &'static [&'static str]) -> SourceControlService {
    let assembly = harness.assembly();
    let authorisation: Arc<dyn AuthorisationDecision> = assembly.authorisation;
    SourceControlService::new(
        SourceControlAdapters {
            objects: assembly.objects,
            incoming: assembly.incoming,
            holds: assembly.holds,
            log: assembly.log,
            commits: assembly.commits,
            landings: assembly.landings,
            derived: assembly.derived,
            drafts: assembly.drafts,
            cache_refs: assembly.cache_refs,
            queue: assembly.queue,
            releases: assembly.releases,
            directory: assembly.directory,
            authorisation: Arc::new(Denying {
                inner: authorisation,
                denied,
            }),
            definitions: assembly.definitions,
        },
        assembly.max_upload_size,
    )
}

/// A decision point that never answers for a repository's whole contents, denies the paths
/// `denied`, and otherwise answers as `inner` does.
struct Denying {
    inner: Arc<dyn AuthorisationDecision>,
    denied: &'static [&'static str],
}

#[async_trait::async_trait]
impl AuthorisationDecision for Denying {
    async fn decide(
        &self,
        subject: &Caller,
        action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        match resource {
            Resource::Contents { .. } => Ok(Decision::Deny),
            Resource::Path { path, .. } if self.denied.contains(&path.to_string().as_str()) => {
                Ok(Decision::Deny)
            }
            Resource::Organisation(_) | Resource::Repository { .. } | Resource::Path { .. } => {
                self.inner.decide(subject, action, resource).await
            }
        }
    }
}

/// A folder is shown for a file under it that the caller may read, not for its own path: a
/// decision point that allows a folder's path and denies everything in it leaves it untold.
pub async fn a_folder_with_nothing_readable_under_it_is_not_shown<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let one = land(
        &repo,
        &ada,
        "one",
        &[("open/a", "1\n"), ("secret/s", "1\n")],
    )
    .await;
    let shown = |entries: Vec<FolderEntry>| {
        entries
            .into_iter()
            .map(|entry| String::from_utf8_lossy(entry.name.as_bytes()).into_owned())
            .collect::<Vec<_>>()
    };

    let denying = deciding(&harness, &["secret/s"]);
    let root = denying.folder(&ada, repo.id, one, &Prefix::whole()).await;
    assert_eq!(shown(root.unwrap()), ["open"]);
    // The control: with the file readable, the folder is shown.
    let allowing = deciding(&harness, &[]);
    let root = allowing.folder(&ada, repo.id, one, &Prefix::whole()).await;
    assert_eq!(shown(root.unwrap()), ["open", "secret"]);
}

/// A changeset that changes no path is told only to who reads the whole repository: not to one
/// reading part of it, nor where an outside decision point never answers for the whole. It is
/// listed only without a path.
pub async fn a_changeset_that_changes_nothing_is_told_only_to_a_reader_of_the_whole_repository<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let one = land(&repo, &ada, "one", &[("open/a", "1\n")]).await;
    let empty = commit(
        &repo,
        &[one],
        "https://id.test ada",
        "empty",
        BTreeMap::new(),
    )
    .await;
    let bea = reader(&harness, &ada, "bea", &["open"]).await;

    let source_control = harness.source_control();
    let told = source_control.changeset(&ada, repo.id, empty).await;
    assert_eq!(told.unwrap().about.unwrap().message, "empty");
    let all = source_control
        .changesets(&ada, repo.id, Some(empty), &Prefix::whole(), 10)
        .await
        .unwrap();
    assert_eq!(messages(&all.changesets), ["empty", "one"]);

    for (source_control, caller) in [
        (harness.source_control(), &bea),
        (deciding(&harness, &[]), &ada),
    ] {
        let told = source_control.changeset(caller, repo.id, empty).await;
        assert_eq!(told.unwrap().about, None);
        for under in [Prefix::whole(), prefix("open")] {
            let listed = source_control
                .changesets(caller, repo.id, Some(empty), &under, 10)
                .await
                .unwrap();
            assert_eq!(messages(&listed.changesets), ["one"]);
        }
    }
}

/// A folder entry last changed further back than the walk reads has no last change, and a
/// history page filtered by a path that no changeset within the walk changes ends there with where
/// to go on. Memory deployments only: it appends that many changesets.
pub async fn the_walk_along_first_parents_stops_at_its_limit<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let old = repo.upload("old").await;
    let mut head = commit(
        &repo,
        &[],
        "https://id.test ada",
        "old",
        BTreeMap::from([(path("old"), regular(old)), (path("busy"), regular(old))]),
    )
    .await;
    for n in 0..WALK_LIMIT {
        let content = repo.upload(&n.to_string()).await;
        head = commit(
            &repo,
            &[head],
            "https://id.test ada",
            "busy",
            BTreeMap::from([(path("busy"), regular(content))]),
        )
        .await;
    }

    let entries = folder(&repo, &ada, head, "").await;
    assert_eq!(
        entries,
        [
            ("busy".to_owned(), REGULAR, "busy".to_owned()),
            ("old".to_owned(), REGULAR, "-".to_owned()),
        ]
    );
    let page = harness
        .source_control()
        .changesets(&ada, repo.id, Some(head), &prefix("old"), 10)
        .await
        .unwrap();
    assert!(page.changesets.is_empty());
    let next = page.next.unwrap();
    let rest = harness
        .source_control()
        .changesets(&ada, repo.id, Some(next), &prefix("old"), 10)
        .await
        .unwrap();
    assert_eq!(messages(&rest.changesets), ["old"]);
    assert_eq!(rest.next, None);
}

/// A changeset's checks are running until each has ended, then passed where each passed; one
/// whose blocking check fails is failed and, once its revert lands, reverted; one with no checks
/// has none.
pub async fn a_changesets_checks_are_summarised_with_whether_it_was_reverted<
    H: RunnerDeployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bot = runner_deployment::runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let plain = land(&repo, &ada, "plain", &[("a", "1\n")]).await;
    let good = land_checks(&repo, &ada, "good", &[check("unit")]).await;
    let summary = |changeset: Address| {
        let checks = harness.checks();
        let ada = &ada;
        let repo = &repo;
        async move {
            checks
                .summaries(ada, repo.id, &[changeset], 0)
                .await
                .unwrap()
                .remove(0)
        }
    };
    let report = |outcome: Outcome| {
        let jobs = harness.jobs();
        let bot = &bot;
        async move {
            let claimed = jobs.claim(bot, 0).await.unwrap().unwrap();
            jobs.report(
                bot,
                claimed.job.id,
                JobResult {
                    outcome,
                    exit_code: Some(i32::from(outcome != Outcome::Passed)),
                    output: Vec::new(),
                },
                Produced::default(),
                1,
            )
            .await
            .unwrap();
        }
    };

    assert_eq!(
        summary(plain).await,
        ChecksSummary {
            state: ChecksState::None,
            reverted: false
        }
    );
    assert_eq!(summary(good).await.state, ChecksState::Running);
    report(Outcome::Passed).await;
    assert_eq!(
        summary(good).await,
        ChecksSummary {
            state: ChecksState::Passed,
            reverted: false
        }
    );

    let bad = runner_deployment::land(&repo, &ada, "bad", &[("a", "2\n")])
        .await
        .unwrap();
    report(Outcome::Failed).await;
    assert_eq!(
        summary(bad).await,
        ChecksSummary {
            state: ChecksState::Failed,
            reverted: true
        }
    );
    assert_ne!(
        repo.harness
            .log()
            .read_ref(repo.id, Ref::Main)
            .await
            .unwrap(),
        Some(bad)
    );
}

/// A changeset's checks are summarised for a reader of part of the repository from the checks
/// whose declaring file it may read, and from no other.
pub async fn a_summary_is_of_the_checks_the_reader_is_shown<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let hidden = land_checks_in(&repo, &ada, "hidden", &[("secret", &[check("unit")])]).await;
    let shown = land_checks_in(&repo, &ada, "shown", &[("open", &[check("lint")])]).await;
    let bea = reader(&harness, &ada, "bea", &["open"]).await;

    let states = |caller: &Caller| {
        let checks = harness.checks();
        let caller = caller.clone();
        let repo = &repo;
        async move {
            checks
                .summaries(&caller, repo.id, &[hidden, shown], 0)
                .await
                .unwrap()
                .into_iter()
                .map(|summary| summary.state)
                .collect::<Vec<_>>()
        }
    };

    assert_eq!(
        states(&bea).await,
        [ChecksState::None, ChecksState::Running]
    );
    // The control: to who reads the whole repository both have a check that has not ended.
    assert_eq!(
        states(&ada).await,
        [ChecksState::Running, ChecksState::Running]
    );
}

/// The log reads a first-parent chain a part at a time: `head` and its first parents up to the
/// most asked, fewer where the chain ends, each with its identifier; and an unknown head is no
/// changeset.
pub async fn the_log_reads_a_first_parent_chain_a_part_at_a_time<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let mut chain = Vec::new();
    for n in 0..5 {
        let content = repo.upload(&n.to_string()).await;
        let parents: Vec<Address> = chain.last().copied().into_iter().collect();
        chain.push(
            commit(
                &repo,
                &parents,
                "https://id.test ada",
                &n.to_string(),
                BTreeMap::from([(path("a"), regular(content))]),
            )
            .await,
        );
    }
    let log = harness.log();
    let ids = |part: &[(Address, Changeset)]| -> Vec<Address> {
        part.iter().map(|(id, _)| *id).collect()
    };

    let first = log.first_parents(repo.id, chain[4], 2).await.unwrap();
    assert_eq!(ids(&first), [chain[4], chain[3]]);
    assert_eq!(first[1].1.message, "3");
    let next = first[1].1.parents[0];
    let second = log.first_parents(repo.id, next, 2).await.unwrap();
    assert_eq!(ids(&second), [chain[2], chain[1]]);
    let last = log
        .first_parents(repo.id, second[1].1.parents[0], 2)
        .await
        .unwrap();
    assert_eq!(ids(&last), [chain[0]]);
    assert!(
        log.first_parents(repo.id, chain[4], 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        log.first_parents(repo.id, Address::of(b"nothing"), 3).await,
        Err(
            app::port::driven::ledger::changeset_log::ChangesetLogError::NotFound(Address::of(
                b"nothing"
            ))
        )
    );
}

/// A file is read as of an older changeset: one edited since, one deleted since, a chunked one and
/// a symbolic link since pointed elsewhere. Without a changeset it is read at `main`. Another repository's changeset and one there is not
/// are answered as not found, and a path the reader may not read is refused at any changeset.
pub async fn a_file_is_read_as_of_the_changeset_named<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let old = land(
        &repo,
        &ada,
        "old",
        &[
            ("open/edited", "1\n"),
            ("open/gone", "g\n"),
            ("secret/s", "1\n"),
        ],
    )
    .await;
    // Only the list is read for the grants: its chunks need not be in the store.
    let chunk = |length| Chunk {
        length,
        digest: [7; 32],
    };
    let list = ChunkList::new(vec![chunk(MAX_CHUNK), chunk(1)])
        .unwrap()
        .encode();
    let list = harness.objects().put(repo.id, list).await.unwrap();
    let large = Change::File(File {
        chunked: true,
        kind: FileKind::Regular,
        content: list,
    });
    let target = repo.upload("edited").await;
    let link = |content| {
        Change::File(File {
            chunked: false,
            kind: FileKind::Symlink,
            content,
        })
    };
    let chunked = commit(
        &repo,
        &[old],
        "https://id.test ada",
        "chunked",
        BTreeMap::from([
            (path("open/large"), large),
            (path("open/link"), link(target)),
        ]),
    )
    .await;
    harness
        .log()
        .compare_and_swap(repo.id, Ref::Main, Some(old), chunked)
        .await
        .unwrap();
    let edited = repo.upload("2\n").await;
    let retargeted = repo.upload("large").await;
    let new = commit(
        &repo,
        &[chunked],
        "https://id.test ada",
        "new",
        BTreeMap::from([
            (path("open/edited"), regular(edited)),
            (path("open/gone"), Change::Deletion),
            (path("open/large"), Change::Deletion),
            (path("open/link"), link(retargeted)),
        ]),
    )
    .await;
    harness
        .log()
        .compare_and_swap(repo.id, Ref::Main, Some(chunked), new)
        .await
        .unwrap();
    let source_control = harness.source_control();
    let read = async |caller: &Caller, at: Option<Address>, file: &str| {
        source_control
            .read_file(caller, repo.id, at, &path(file))
            .await
    };
    let url = async |at: Option<Address>, file: &str| read(&ada, at, file).await.unwrap().download;

    let of = |content: Address| format!("/{}/{content}", repo.id);

    let at_old = url(Some(old), "open/edited").await.url;
    assert!(at_old.ends_with(&of(Address::of(b"1\n"))), "{at_old}");
    let at_main = url(None, "open/edited").await.url;
    assert!(at_main.ends_with(&of(edited)), "{at_main}");
    let deleted = url(Some(old), "open/gone").await.url;
    assert!(deleted.ends_with(&of(Address::of(b"g\n"))), "{deleted}");
    for gone in ["open/gone", "open/large"] {
        assert_eq!(
            read(&ada, None, gone).await.err(),
            Some(SourceControlError::ReadFile(ReadFileError::NotFound(path(
                gone
            ))))
        );
    }
    let large = read(&ada, Some(chunked), "open/large").await.unwrap();
    assert!(large.chunked);
    assert_eq!(large.chunks.len(), 2);

    // A symbolic link is answered as one, its content the target it had then.
    let linked = read(&ada, Some(chunked), "open/link").await.unwrap();
    assert_eq!(linked.kind, FileKind::Symlink);
    let url = linked.download.url;
    assert!(url.ends_with(&of(target)), "{url}");

    let other = harness.repository(&ada, "other").await;
    let elsewhere = land(&other, &ada, "elsewhere", &[("open/edited", "o\n")]).await;
    for unknown in [elsewhere, Address::of(b"nothing")] {
        assert_eq!(
            read(&ada, Some(unknown), "open/edited").await.err(),
            Some(SourceControlError::ReadFile(ReadFileError::Log(
                ChangesetLogError::NotFound(unknown)
            )))
        );
    }

    let bea = reader(&harness, &ada, "bea", &["open"]).await;
    // Refused alike whether the changeset holds a file there or not (ADR 0064).
    for file in ["secret/s", "secret/none"] {
        assert_eq!(
            read(&bea, Some(old), file).await.err(),
            Some(SourceControlError::Access(AccessError::PathsDenied {
                access: Access::Read,
                paths: BTreeSet::from([path(file)]),
            }))
        );
    }
    // The control: the reader reads the old version of a path it may read.
    assert!(read(&bea, Some(old), "open/gone").await.is_ok());
}
