//! Browsing a repository's changesets through the in-memory adapters, and what a folder and a page
//! of history ask of the ports as the repository grows.

#[cfg(test)]
pub mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use app::domain::index::blame::Blame;
use app::domain::index::file_version::FileVersionNode;
use app::domain::ledger::changeset::{Change, Changeset};
use app::domain::ledger::proposal::ProposalName;
use app::domain::organisation::principal::Caller;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::ancestry::Skip;
use app::domain::store::file::{File, FileKind};
use app::domain::store::path::{Path, Prefix};
use app::domain::store::tree::Tree;
use app::domain::workspaces::draft::Edit;
use app::port::driven::index::derived_data::{DerivedData, DerivedDataError};
use app::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use app::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, AuthorisationError, Decision, Resource,
};
use app::port::driving::workspaces::source_control::SourceControl;
use app::use_case::workspaces::source_control::{SourceControlAdapters, SourceControlService};
use common::Harness;
use test_support::contract::{Deployment, changesets, draft};

#[tokio::test]
async fn a_changeset_is_answered_with_its_parents_author_time_message_and_bot() {
    changesets::a_changeset_is_answered_with_its_parents_author_time_message_and_bot::<Harness>()
        .await;
}

#[tokio::test]
async fn a_history_page_follows_first_parents_from_main_and_goes_on_from_next() {
    changesets::a_history_page_follows_first_parents_from_main_and_goes_on_from_next::<Harness>()
        .await;
}

#[tokio::test]
async fn a_history_through_a_merge_follows_first_parents() {
    changesets::a_history_through_a_merge_follows_first_parents::<Harness>().await;
}

#[tokio::test]
async fn a_history_filtered_by_a_path_lists_the_changesets_that_change_at_or_under_it() {
    changesets::a_history_filtered_by_a_path_lists_the_changesets_that_change_at_or_under_it::<
        Harness,
    >()
    .await;
}

#[tokio::test]
async fn a_folder_lists_its_entries_with_the_changeset_that_last_changed_each() {
    changesets::a_folder_lists_its_entries_with_the_changeset_that_last_changed_each::<Harness>()
        .await;
}

#[tokio::test]
async fn a_partial_reader_learns_nothing_of_the_paths_it_may_not_read() {
    changesets::a_partial_reader_learns_nothing_of_the_paths_it_may_not_read::<Harness>().await;
}

#[tokio::test]
async fn a_first_changeset_differs_from_nothing() {
    changesets::a_first_changeset_differs_from_nothing::<Harness>().await;
}

#[tokio::test]
async fn a_changeset_differs_from_its_first_parent_or_the_base_given() {
    changesets::a_changeset_differs_from_its_first_parent_or_the_base_given::<Harness>().await;
}

#[tokio::test]
async fn a_merge_differs_from_its_first_parent() {
    changesets::a_merge_differs_from_its_first_parent::<Harness>().await;
}

#[tokio::test]
async fn binary_large_and_mode_changes_are_marked_and_not_counted() {
    changesets::binary_large_and_mode_changes_are_marked_and_not_counted::<Harness>().await;
}

#[tokio::test]
async fn a_difference_of_too_many_files_reads_no_content() {
    changesets::a_difference_of_too_many_files_reads_no_content::<Harness>().await;
}

#[tokio::test]
async fn a_difference_counts_only_the_files_the_caller_may_read() {
    changesets::a_difference_counts_only_the_files_the_caller_may_read::<Harness>().await;
}

#[tokio::test]
async fn a_difference_of_too_many_bytes_answers_only_its_counts() {
    changesets::a_difference_of_too_many_bytes_answers_only_its_counts::<Harness>().await;
}

#[tokio::test]
async fn a_folder_with_nothing_readable_under_it_is_not_shown() {
    changesets::a_folder_with_nothing_readable_under_it_is_not_shown::<Harness>().await;
}

#[tokio::test]
async fn a_changeset_that_changes_nothing_is_told_only_to_a_reader_of_the_whole_repository() {
    changesets::a_changeset_that_changes_nothing_is_told_only_to_a_reader_of_the_whole_repository::<Harness>().await;
}

#[tokio::test]
async fn the_walk_along_first_parents_stops_at_its_limit() {
    changesets::the_walk_along_first_parents_stops_at_its_limit::<Harness>().await;
}

#[tokio::test]
async fn a_changesets_checks_are_summarised_with_whether_it_was_reverted() {
    changesets::a_changesets_checks_are_summarised_with_whether_it_was_reverted::<Harness>().await;
}

#[tokio::test]
async fn a_summary_is_of_the_checks_the_reader_is_shown() {
    changesets::a_summary_is_of_the_checks_the_reader_is_shown::<Harness>().await;
}

/// Counts every call made to the ports it stands in front of.
#[cfg(test)]
#[derive(Default)]
struct Calls(AtomicUsize);

#[cfg(test)]
impl Calls {
    fn one(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    fn taken(&self) -> usize {
        self.0.swap(0, Ordering::Relaxed)
    }
}

/// A port that counts each call in `calls` and answers as `inner` does.
#[cfg(test)]
struct Counted<T: ?Sized> {
    inner: Arc<T>,
    calls: Arc<Calls>,
}

#[async_trait::async_trait]
impl DerivedData for Counted<dyn DerivedData> {
    async fn root(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<Address, DerivedDataError> {
        self.calls.one();
        self.inner.root(repository, changeset).await
    }

    async fn tree(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<Tree, DerivedDataError> {
        self.calls.one();
        self.inner.tree(repository, address).await
    }

    async fn put_file_versions(
        &self,
        repository: RepositoryId,
        changeset: Address,
        value: BTreeMap<Path, Address>,
        nodes: BTreeMap<Address, FileVersionNode>,
    ) -> Result<(), DerivedDataError> {
        self.calls.one();
        self.inner
            .put_file_versions(repository, changeset, value, nodes)
            .await
    }

    async fn file_versions(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<Option<BTreeMap<Path, Address>>, DerivedDataError> {
        self.calls.one();
        self.inner.file_versions(repository, changeset).await
    }

    async fn file_version_node(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<FileVersionNode, DerivedDataError> {
        self.calls.one();
        self.inner.file_version_node(repository, address).await
    }

    async fn put_skip(
        &self,
        repository: RepositoryId,
        changeset: Address,
        skip: Skip,
    ) -> Result<(), DerivedDataError> {
        self.calls.one();
        self.inner.put_skip(repository, changeset, skip).await
    }

    async fn skip(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<Option<Skip>, DerivedDataError> {
        self.calls.one();
        self.inner.skip(repository, changeset).await
    }

    async fn put_blame(
        &self,
        repository: RepositoryId,
        node: Address,
        blame: Blame,
    ) -> Result<(), DerivedDataError> {
        self.calls.one();
        self.inner.put_blame(repository, node, blame).await
    }

    async fn blame(
        &self,
        repository: RepositoryId,
        node: Address,
    ) -> Result<Option<Blame>, DerivedDataError> {
        self.calls.one();
        self.inner.blame(repository, node).await
    }
}

#[async_trait::async_trait]
impl ChangesetLog for Counted<dyn ChangesetLog> {
    async fn append(
        &self,
        repository: RepositoryId,
        changeset: Changeset,
    ) -> Result<Address, ChangesetLogError> {
        self.calls.one();
        self.inner.append(repository, changeset).await
    }

    async fn get(
        &self,
        repository: RepositoryId,
        id: Address,
    ) -> Result<Changeset, ChangesetLogError> {
        self.calls.one();
        self.inner.get(repository, id).await
    }

    async fn first_parent_chain(
        &self,
        repository: RepositoryId,
        head: Option<Address>,
        base: Option<Address>,
        limit: usize,
    ) -> Result<Option<Vec<Changeset>>, ChangesetLogError> {
        self.calls.one();
        self.inner
            .first_parent_chain(repository, head, base, limit)
            .await
    }

    async fn first_parents(
        &self,
        repository: RepositoryId,
        head: Address,
        limit: usize,
    ) -> Result<Vec<(Address, Changeset)>, ChangesetLogError> {
        self.calls.one();
        self.inner.first_parents(repository, head, limit).await
    }

    async fn read_ref(
        &self,
        repository: RepositoryId,
        name: Ref,
    ) -> Result<Option<Address>, ChangesetLogError> {
        self.calls.one();
        self.inner.read_ref(repository, name).await
    }

    async fn compare_and_swap(
        &self,
        repository: RepositoryId,
        name: Ref,
        expected: Option<Address>,
        new: Address,
    ) -> Result<(), ChangesetLogError> {
        self.calls.one();
        self.inner
            .compare_and_swap(repository, name, expected, new)
            .await
    }

    async fn delete_ref(
        &self,
        repository: RepositoryId,
        name: Ref,
        expected: Address,
    ) -> Result<(), ChangesetLogError> {
        self.calls.one();
        self.inner.delete_ref(repository, name, expected).await
    }

    async fn folder_refs(
        &self,
        repository: RepositoryId,
    ) -> Result<BTreeMap<Path, Address>, ChangesetLogError> {
        self.calls.one();
        self.inner.folder_refs(repository).await
    }

    async fn proposal_refs(
        &self,
        repository: RepositoryId,
    ) -> Result<BTreeMap<ProposalName, Address>, ChangesetLogError> {
        self.calls.one();
        self.inner.proposal_refs(repository).await
    }

    async fn changesets(
        &self,
        repository: RepositoryId,
        after: Option<Address>,
        limit: usize,
    ) -> Result<Vec<(Address, Changeset)>, ChangesetLogError> {
        self.calls.one();
        self.inner.changesets(repository, after, limit).await
    }
}

#[async_trait::async_trait]
impl AuthorisationDecision for Counted<dyn AuthorisationDecision> {
    async fn decide(
        &self,
        subject: &Caller,
        action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        self.calls.one();
        self.inner.decide(subject, action, resource).await
    }

    async fn decide_all(
        &self,
        subject: &Caller,
        action: Action,
        resources: &[Resource],
    ) -> Result<Vec<Decision>, AuthorisationError> {
        self.calls.one();
        self.inner.decide_all(subject, action, resources).await
    }
}

/// A repository holding `bulk` files under `bulk/` beside `README`, `docs/a` and `docs/b`, after
/// three further landings, and its owner.
#[cfg(test)]
async fn filled(bulk: usize) -> (Harness, Caller, RepositoryId) {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let name = draft("bulk");
    let content = repo.upload_for(&ada, &name, "x\n").await;
    let file = Change::File(File {
        chunked: false,
        kind: FileKind::Regular,
        content,
    });
    let mut edits: BTreeMap<Path, Edit> = (0..bulk)
        .map(|n| {
            let path: Path = format!("bulk/{}/{n}", n % 100).parse().unwrap();
            (path, Edit::Record(file))
        })
        .collect();
    for path in ["README", "docs/a", "docs/b"] {
        edits.insert(path.parse().unwrap(), Edit::Record(file));
    }
    let source_control = harness.source_control();
    source_control
        .open_workspace(&ada, repo.id, &name)
        .await
        .unwrap();
    source_control
        .snapshot(&ada, repo.id, &name, edits, Vec::new())
        .await
        .unwrap();
    repo.land(&ada, &name, "bulk").await.unwrap();
    for (message, path) in [("a", "docs/a"), ("readme", "README"), ("one", "bulk/0/0")] {
        let draft = draft(message);
        repo.stage(&ada, &draft, &[(path, message)]).await;
        repo.land(&ada, &draft, message).await.unwrap();
    }
    let id = repo.id;
    (harness, ada, id)
}

/// The calls a folder at the root, the folder `docs` and a page of history each make in a
/// repository holding `bulk` files under `bulk/` beside `README`, `docs/a` and `docs/b`, after
/// three further landings, as its owner asks for them.
#[cfg(test)]
async fn calls_with(bulk: usize) -> [usize; 4] {
    let (harness, ada, repo) = filled(bulk).await;
    let calls = Arc::new(Calls::default());
    let assembly = harness.assembly();
    let log: Arc<dyn ChangesetLog> = assembly.log;
    let derived: Arc<dyn DerivedData> = assembly.derived;
    let authorisation: Arc<dyn AuthorisationDecision> = assembly.authorisation;
    let counted = SourceControlService::new(
        SourceControlAdapters {
            objects: assembly.objects,
            incoming: assembly.incoming,
            holds: assembly.holds,
            log: Arc::new(Counted {
                inner: log,
                calls: Arc::clone(&calls),
            }),
            commits: assembly.commits,
            landings: assembly.landings,
            derived: Arc::new(Counted {
                inner: derived,
                calls: Arc::clone(&calls),
            }),
            drafts: assembly.drafts,
            cache_refs: assembly.cache_refs,
            queue: assembly.queue,
            releases: assembly.releases,
            directory: assembly.directory,
            authorisation: Arc::new(Counted {
                inner: authorisation,
                calls: Arc::clone(&calls),
            }),
            definitions: assembly.definitions,
        },
        assembly.max_upload_size,
    );
    let main = harness
        .log()
        .read_ref(repo, Ref::Main)
        .await
        .unwrap()
        .unwrap();
    let one_folder = harness
        .source_control()
        .folder(
            &ada,
            repo,
            main,
            &Prefix::from("bulk/7".parse::<Path>().unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(one_folder.len(), (0..bulk).filter(|n| n % 100 == 7).count());
    let root = counted
        .folder(&ada, repo, main, &Prefix::whole())
        .await
        .unwrap();
    assert_eq!(root.len(), 3);
    let root = calls.taken();
    let docs = counted
        .folder(
            &ada,
            repo,
            main,
            &Prefix::from("docs".parse::<Path>().unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(docs.len(), 2);
    let docs = calls.taken();
    let page = counted
        .changesets(&ada, repo, None, &Prefix::whole(), 2)
        .await
        .unwrap();
    assert_eq!(page.changesets.len(), 2);
    let page = calls.taken();
    let filtered = counted
        .changesets(
            &ada,
            repo,
            None,
            &Prefix::from("docs".parse::<Path>().unwrap()),
            2,
        )
        .await
        .unwrap();
    assert_eq!(filtered.changesets.len(), 2);
    [root, docs, page, calls.taken()]
}

/// A folder and a page of history ask the ports as often in a repository of 100,000 files as in
/// one of ten.
#[tokio::test]
async fn a_folder_and_a_page_of_history_ask_no_more_as_the_repository_grows() {
    let small = calls_with(10).await;
    let large = calls_with(100_000).await;
    assert_eq!(small, large, "{small:?} against {large:?}");
    // The control: each read asks the ports at all, so the counts measure them.
    assert!(small.iter().all(|calls| *calls > 0), "{small:?}");
}

/// What one read asked the authorisation decision about paths: how many paths in all, and the most
/// in one question.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct Asked {
    paths: usize,
    most: usize,
}

/// A decision point that records what it is asked about paths, never allows a repository's whole
/// contents, denies the paths under `bulk/` where `refuse_bulk`, and otherwise answers as `inner`
/// does.
#[cfg(test)]
struct Recording {
    inner: Arc<dyn AuthorisationDecision>,
    refuse_bulk: bool,
    asked: std::sync::Mutex<Asked>,
}

#[cfg(test)]
impl Recording {
    fn taken(&self) -> Asked {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }

    fn refuses(&self, resource: &Resource) -> bool {
        match resource {
            Resource::Contents { .. } => true,
            Resource::Path { path, .. } => {
                self.refuse_bulk && path.to_string().starts_with("bulk/")
            }
            Resource::Organisation(_) | Resource::Repository { .. } => false,
        }
    }
}

#[async_trait::async_trait]
impl AuthorisationDecision for Recording {
    async fn decide(
        &self,
        subject: &Caller,
        action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        if self.refuses(resource) {
            return Ok(Decision::Deny);
        }
        self.inner.decide(subject, action, resource).await
    }

    async fn decide_all(
        &self,
        subject: &Caller,
        action: Action,
        resources: &[Resource],
    ) -> Result<Vec<Decision>, AuthorisationError> {
        let paths = resources
            .iter()
            .filter(|resource| matches!(resource, Resource::Path { .. }))
            .count();
        {
            let mut asked = self
                .asked
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            asked.paths += paths;
            asked.most = asked.most.max(paths);
        }
        let allowed = self.inner.decide_all(subject, action, resources).await?;
        Ok(resources
            .iter()
            .zip(allowed)
            .map(|(resource, decision)| {
                if self.refuses(resource) {
                    Decision::Deny
                } else {
                    decision
                }
            })
            .collect())
    }
}

/// What the root folder, the folder `docs` and a page of history each ask about paths of a reader
/// whom a decision point answers path by path, in a repository holding `bulk` files under `bulk/`
/// beside `README`, `docs/a` and `docs/b`; and the names the root folder shows.
#[cfg(test)]
async fn asked_with(bulk: usize, refuse_bulk: bool) -> ([Asked; 3], Vec<String>) {
    let (harness, ada, repo) = filled(bulk).await;
    let assembly = harness.assembly();
    let recording = Arc::new(Recording {
        inner: assembly.authorisation,
        refuse_bulk,
        asked: std::sync::Mutex::default(),
    });
    let source_control = SourceControlService::new(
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
            authorisation: recording.clone(),
            definitions: assembly.definitions,
        },
        assembly.max_upload_size,
    );
    let main = harness
        .log()
        .read_ref(repo, Ref::Main)
        .await
        .unwrap()
        .unwrap();
    let root = source_control
        .folder(&ada, repo, main, &Prefix::whole())
        .await
        .unwrap();
    let names = root
        .iter()
        .map(|entry| String::from_utf8_lossy(entry.name.as_bytes()).into_owned())
        .collect();
    let root = recording.taken();
    let docs = Prefix::from("docs".parse::<Path>().unwrap());
    let entries = source_control
        .folder(&ada, repo, main, &docs)
        .await
        .unwrap();
    assert_eq!(entries.len(), 2);
    let docs = recording.taken();
    source_control
        .changesets(&ada, repo, None, &Prefix::whole(), 2)
        .await
        .unwrap();
    ([root, docs, recording.taken()], names)
}

/// A reader answered path by path is asked about as many paths in a repository of 100,000 files
/// as in one of 100, which fills a question, and no question holds more than 100.
#[tokio::test]
async fn a_reader_answered_path_by_path_is_asked_no_more_as_the_repository_grows() {
    let (small, names) = asked_with(100, false).await;
    let (large, _) = asked_with(100_000, false).await;
    assert_eq!(names, ["README", "bulk", "docs"]);
    assert_eq!(small, large);
    assert!(large.iter().all(|asked| asked.most <= 100), "{large:?}");
    // The control: each read asks about paths at all.
    assert!(small.iter().all(|asked| asked.paths > 0), "{small:?}");
}

/// A folder whose every file is refused is asked about 100 paths to a question.
#[tokio::test]
async fn a_refused_folder_is_asked_about_a_hundred_paths_at_a_time() {
    let ([root, _, page], names) = asked_with(1_000, true).await;
    assert_eq!(names, ["README", "docs"]);
    assert!(root.paths > 1_000, "{root:?}");
    assert!(root.most <= 100, "{root:?}");
    assert!(page.most <= 100, "{page:?}");
}

#[tokio::test]
async fn the_log_reads_a_first_parent_chain_a_part_at_a_time() {
    changesets::the_log_reads_a_first_parent_chain_a_part_at_a_time::<Harness>().await;
}

#[tokio::test]
async fn a_file_is_read_as_of_the_changeset_named() {
    changesets::a_file_is_read_as_of_the_changeset_named::<Harness>().await;
}
