//! Collection: the `worker` role deletes each repository's objects that nothing references, a
//! grace after a first sweep found them so, in two passes (ADR 0083).
//!
//! Each sweep of a repository computes what is live, then does pass two over the marks earlier
//! sweeps left and pass one over the objects themselves:
//!
//! - **Pass two** claims each mark at least a grace old whose object is still not live, deletes
//!   the claimed objects, then their marks. A mark whose object is live again is removed.
//! - **Pass one** marks each object that is not live, is not marked, and was written more than a
//!   grace ago.
//!
//! A request that references an object removes its unclaimed mark first, in a transaction of its
//! own, and answers a claimed one as missing; so an object referenced after a sweep read the live
//! set is never deleted, since the claim and the removal of the mark cannot both succeed.
//!
//! What is live is what any changeset the log holds references, on a ref or not, what a draft or a
//! job holds by an accepted upload (ADR 0113), what the open workspaces stage, what the cache refs
//! hold, and what the jobs and runs left; trees in the object store are followed to their files,
//! and chunked files to their chunks (ADR 0082). The roots are read from the most fleeting to the
//! most lasting, so that a reference moving from one to another meanwhile, as an accepted upload
//! does when it is recorded and a workspace's files do when it lands, is read in one of them.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use chunking::ChunkList;

use crate::domain::checks::job::empty_output_tree;
use crate::domain::ledger::changeset::Change;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::file::File;
use crate::domain::store::tree::{Entry, Tree};
use crate::observability::{COLLECTION_OBJECTS, COLLECTION_SWEEPS};
use crate::port::driven::checks::cache_refs::CacheRefs;
use crate::port::driven::checks::job_queue::JobQueue;
use crate::port::driven::ledger::changeset_log::ChangesetLog;
use crate::port::driven::store::collection_marks::CollectionMarks;
use crate::port::driven::store::collection_schedule::{
    CollectionClaim, CollectionSchedule, Standing,
};
use crate::port::driven::store::content_holds::ContentHolds;
use crate::port::driven::store::object_store::ObjectStore;
use crate::port::driven::workspaces::draft_store::DraftStore;
use crate::use_case::environment::BackgroundEnvironment;
use crate::use_case::organisation::backups::{Renewal, seconds};
use crate::use_case::organisation::bundle_writing::Progress;
use crate::use_case::organisation::ownership::Ownership;

/// How long after a sweep of a repository the next is due, by default.
pub const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// How old an unreferenced object is before it is marked, and a mark before it is claimed, by
/// default.
pub const GRACE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// The shortest grace a deployment may set.
pub const MIN_GRACE: Duration = Duration::from_secs(2 * 24 * 60 * 60);
/// How long a claim on a repository's schedule lasts; a sweep renews it between its steps.
pub const LEASE: Duration = Duration::from_secs(15 * 60);
/// How long a repository whose sweep failed waits before it is tried again, at most.
pub const RETRY: Duration = Duration::from_secs(60 * 60);
/// How long [`Collections::run`] waits where nothing is due.
pub const IDLE_WAIT: Duration = Duration::from_secs(60);
/// How many changesets, objects or marks one step reads or deletes.
const PAGE: usize = 1000;

/// What the sweeps keep to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CollectionSettings {
    /// How long after a sweep of a repository the next is due.
    pub interval: Duration,
    /// How old an unreferenced object is before it is marked, and a mark before it is claimed;
    /// at least [`MIN_GRACE`].
    pub grace: Duration,
}

impl Default for CollectionSettings {
    fn default() -> Self {
        Self {
            interval: INTERVAL,
            grace: GRACE,
        }
    }
}

/// What one sweep of a repository did.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Collected {
    /// Objects pass one marked.
    pub marked: u64,
    /// Objects pass two deleted.
    pub deleted: u64,
    /// Marks removed because their objects were live again.
    pub kept: u64,
}

/// Why a sweep of a repository stopped.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum CollectError {
    /// The sweep lost its claim on the repository and stopped between two steps.
    Stopped,
    /// A port failed, or an object a root reaches could not be read; carries a description.
    /// Nothing the sweep could not account for is deleted.
    Failed(String),
    /// The object store is not known to be this installation's, so nothing was read or deleted;
    /// carries why.
    Refused(String),
}

impl fmt::Display for CollectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopped => write!(f, "the sweep lost its claim on the repository"),
            Self::Failed(error) | Self::Refused(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for CollectError {}

fn failed(error: impl fmt::Display) -> CollectError {
    CollectError::Failed(error.to_string())
}

/// The ports a sweep reads the roots from and collects in.
#[derive(Clone)]
pub struct CollectionPorts {
    /// The objects, listed and deleted.
    pub objects: Arc<dyn ObjectStore>,
    /// The marks.
    pub marks: Arc<dyn CollectionMarks>,
    /// What drafts and jobs hold by their accepted uploads.
    pub holds: Arc<dyn ContentHolds>,
    /// The changesets.
    pub log: Arc<dyn ChangesetLog>,
    /// The open workspaces.
    pub drafts: Arc<dyn DraftStore>,
    /// The cache refs and the workspace cache refs.
    pub cache_refs: Arc<dyn CacheRefs>,
    /// The jobs and runs.
    pub queue: Arc<dyn JobQueue>,
}

/// One sweep of one repository.
pub struct Collect<'a> {
    /// Where it reads and deletes.
    pub ports: &'a CollectionPorts,
    /// How old an unreferenced object is before it is marked, and a mark before it is claimed.
    pub grace: Duration,
    /// What it tells between its steps; it may stop the sweep.
    pub progress: &'a dyn Progress,
}

/// What the roots reach, gathered as they are read.
#[derive(Default)]
struct Reached {
    /// Every object reached.
    objects: BTreeSet<Address>,
    /// The chunk lists of chunked files, whose chunks are reached too.
    lists: BTreeSet<Address>,
    /// Every tree whose entries were read or are to be read. Apart from `objects`, since a tree's
    /// bytes may be a file's or a stream's too, and reaching it as one of those first must not
    /// leave its entries unread.
    expanded: BTreeSet<Address>,
    /// Trees in the object store whose entries are still to read.
    trees: Vec<Address>,
}

impl Reached {
    fn file(&mut self, file: File) {
        self.objects.insert(file.content);
        if file.chunked {
            self.lists.insert(file.content);
        }
    }

    fn tree(&mut self, tree: Address) {
        self.objects.insert(tree);
        if tree != empty_output_tree() && self.expanded.insert(tree) {
            self.trees.push(tree);
        }
    }
}

impl Collect<'_> {
    async fn proceed(&self) -> Result<(), CollectError> {
        if self.progress.proceed().await {
            Ok(())
        } else {
            Err(CollectError::Stopped)
        }
    }

    /// Checks that the sweep still holds its claim, however recently it last did, just before a
    /// batch of deletions; a sweep that stalled past its lease, while another claimed the
    /// repository, then deletes nothing more.
    async fn confirm(&self) -> Result<(), CollectError> {
        if self.progress.confirm().await {
            Ok(())
        } else {
            Err(CollectError::Stopped)
        }
    }

    /// Sweeps `repository` at `now`.
    ///
    /// # Errors
    ///
    /// [`CollectError`] naming why it stopped; what it deleted before stays deleted, and what it
    /// claimed is deleted by the next sweep.
    pub async fn run(&self, repository: RepositoryId, now: i64) -> Result<Collected, CollectError> {
        let live = self.live(repository).await?;
        let before = now.saturating_sub(seconds(self.grace));
        let mut collected = self.pass_two(repository, &live, before).await?;
        collected.marked = self.pass_one(repository, &live, before, now).await?;
        Ok(collected)
    }

    /// Every object of `repository` a root reaches.
    async fn live(&self, repository: RepositoryId) -> Result<BTreeSet<Address>, CollectError> {
        let ports = self.ports;
        let mut reached = Reached::default();
        reached
            .objects
            .extend(ports.holds.holds(repository).await.map_err(failed)?);
        for file in ports.drafts.staged(repository).await.map_err(failed)? {
            reached.file(file);
        }
        let referenced = ports.queue.referenced(repository).await.map_err(failed)?;
        reached.objects.extend(referenced.objects);
        for file in referenced.files {
            reached.file(file);
        }
        for tree in referenced.trees {
            reached.tree(tree);
        }
        for tree in ports.cache_refs.trees(repository).await.map_err(failed)? {
            reached.tree(tree);
        }
        let mut after = None;
        loop {
            self.proceed().await?;
            let page = ports
                .log
                .changesets(repository, after, PAGE)
                .await
                .map_err(failed)?;
            for (_, changeset) in &page {
                for change in changeset.changes.values() {
                    match change {
                        Change::File(file) => reached.file(*file),
                        Change::Deletion => {}
                    }
                }
            }
            after = match page.last() {
                Some((id, _)) if page.len() == PAGE => Some(*id),
                Some(_) | None => break,
            };
        }
        while let Some(address) = reached.trees.pop() {
            self.proceed().await?;
            let bytes = self.read(repository, address, "tree").await?;
            let tree =
                Tree::decode(&bytes).map_err(|error| failed(format!("tree {address}: {error}")))?;
            for entry in tree.entries.into_values() {
                match entry {
                    Entry::Directory(subtree) => reached.tree(subtree),
                    Entry::File(file) => reached.file(file),
                }
            }
        }
        for list in std::mem::take(&mut reached.lists) {
            self.proceed().await?;
            let bytes = self.read(repository, list, "chunk list").await?;
            let chunks = ChunkList::decode(&bytes)
                .map_err(|error| failed(format!("chunk list {list}: {error}")))?;
            reached.objects.extend(
                chunks
                    .chunks()
                    .iter()
                    .map(|chunk| Address::from_digest(chunk.digest)),
            );
        }
        Ok(reached.objects)
    }

    /// The object at `address`, which a root reaches; a sweep that cannot read it cannot know what
    /// it reaches, and stops.
    async fn read(
        &self,
        repository: RepositoryId,
        address: Address,
        what: &str,
    ) -> Result<Vec<u8>, CollectError> {
        self.ports
            .objects
            .get(repository, address)
            .await
            .map_err(|error| failed(format!("the {what} {address} a root reaches: {error}")))
    }

    /// Claims and deletes the objects marked at or before `before` that are still not `live`, and
    /// unmarks those that are.
    async fn pass_two(
        &self,
        repository: RepositoryId,
        live: &BTreeSet<Address>,
        before: i64,
    ) -> Result<Collected, CollectError> {
        let ports = self.ports;
        let mut again = Vec::new();
        let mut due = Vec::new();
        let mut claimed = Vec::new();
        for mark in ports.marks.marks(repository).await.map_err(failed)? {
            if live.contains(&mark.address) {
                // A claimed mark fails every reference, so a live object can hold one only where
                // something referenced it without asking; it is kept all the same.
                again.push(mark.address);
            } else if mark.claimed {
                // Claimed by a sweep that stopped before it deleted.
                claimed.push(mark.address);
            } else if mark.marked_at <= before {
                due.push(mark.address);
            }
        }
        for page in again.chunks(PAGE) {
            ports.marks.unmark(repository, page).await.map_err(failed)?;
        }
        for page in due.chunks(PAGE) {
            self.proceed().await?;
            claimed.extend(ports.marks.claim(repository, page).await.map_err(failed)?);
        }
        for page in claimed.chunks(PAGE) {
            self.confirm().await?;
            ports
                .objects
                .remove(repository, page)
                .await
                .map_err(failed)?;
            ports.marks.unmark(repository, page).await.map_err(failed)?;
        }
        Ok(Collected {
            marked: 0,
            deleted: count(claimed.len()),
            kept: count(again.len()),
        })
    }

    /// Marks at `now` each object written at or before `before` that is not `live` and not marked.
    async fn pass_one(
        &self,
        repository: RepositoryId,
        live: &BTreeSet<Address>,
        before: i64,
        now: i64,
    ) -> Result<u64, CollectError> {
        let ports = self.ports;
        let marked: BTreeSet<Address> = ports
            .marks
            .marks(repository)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|mark| mark.address)
            .collect();
        let mut count_marked: u64 = 0;
        let mut after = None;
        loop {
            self.proceed().await?;
            let page = ports
                .objects
                .written(repository, after, PAGE)
                .await
                .map_err(failed)?;
            let unreferenced: Vec<Address> = page
                .iter()
                .filter(|object| {
                    object.written_at <= before
                        && !live.contains(&object.address)
                        && !marked.contains(&object.address)
                })
                .map(|object| object.address)
                .collect();
            if !unreferenced.is_empty() {
                ports
                    .marks
                    .mark(repository, &unreferenced, now)
                    .await
                    .map_err(failed)?;
                count_marked = count_marked.saturating_add(count(unreferenced.len()));
            }
            after = match page.last() {
                Some(object) if page.len() == PAGE => Some(object.address),
                Some(_) | None => break,
            };
        }
        Ok(count_marked)
    }
}

fn count(length: usize) -> u64 {
    u64::try_from(length).unwrap_or(u64::MAX)
}

/// How one pass of [`Collections`] ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Swept {
    /// Nothing was due.
    Idle,
    /// The schedule could not be claimed from.
    Unavailable,
    /// The claimed repository was swept, or left as its standing asks.
    Done,
    /// A step failed; the repository is due again after [`RETRY`].
    Failed,
}

/// Collects the repositories one at a time, each on its schedule.
pub struct Collections<E> {
    /// When each repository is due, and its claim.
    pub schedule: Arc<dyn CollectionSchedule>,
    /// Where the sweeps read and delete.
    pub ports: CollectionPorts,
    /// What the sweeps keep to.
    pub settings: CollectionSettings,
    /// Whether the object store is this installation's own, asked before each sweep.
    pub ownership: Arc<Ownership>,
    /// The time, a way to wait, and the log.
    pub environment: Arc<E>,
}

impl<E> Collections<E>
where
    E: BackgroundEnvironment + Send + Sync,
{
    /// Sweeps until the future is dropped.
    pub async fn run(&self) {
        loop {
            match self.pass().await {
                Swept::Idle | Swept::Unavailable => self.environment.sleep(IDLE_WAIT).await,
                Swept::Done | Swept::Failed => {}
            }
        }
    }

    /// Claims one due repository and sweeps it, or does what its standing asks.
    pub async fn pass(&self) -> Swept {
        let now = self.environment.now();
        let claim = match self.schedule.claim(now, seconds(LEASE)).await {
            Ok(Some(claim)) => claim,
            Ok(None) => return Swept::Idle,
            Err(error) => {
                self.environment.log(&format!("{error}"));
                return Swept::Unavailable;
            }
        };
        let outcome = self.sweep(&claim).await;
        let label = match &outcome {
            Ok(Some(_)) => "swept",
            Ok(None) => "skipped",
            Err(CollectError::Stopped) => "stopped",
            Err(CollectError::Failed(_)) => "failed",
            Err(CollectError::Refused(_)) => "refused",
        };
        metrics::counter!(COLLECTION_SWEEPS, "outcome" => label).increment(1);
        if let Ok(Some(collected)) = &outcome {
            for (what, value) in [
                ("marked", collected.marked),
                ("deleted", collected.deleted),
                ("kept", collected.kept),
            ] {
                metrics::counter!(COLLECTION_OBJECTS, "outcome" => what).increment(value);
            }
        }
        let finished = self.environment.now();
        let interval = seconds(self.settings.interval);
        let next = match &outcome {
            Ok(_) => finished.saturating_add(interval),
            Err(error) => {
                self.environment.log(&format!(
                    "the collection of repository {} failed: {error}",
                    claim.repository.value()
                ));
                finished.saturating_add(interval.min(seconds(RETRY)))
            }
        };
        if let Err(error) = self.schedule.finish(&claim, next).await {
            // The claim lapses on its own, and the repository is claimed again then.
            self.environment.log(&format!("{error}"));
        }
        if outcome.is_ok() {
            Swept::Done
        } else {
            Swept::Failed
        }
    }

    /// Sweeps the repository `claim` holds where it is live; `None` where it is not. A deleted
    /// repository is left for its purge, and the schedule of a purged one is dropped.
    async fn sweep(&self, claim: &CollectionClaim) -> Result<Option<Collected>, CollectError> {
        match claim.standing {
            Standing::Live => {
                self.ownership
                    .check()
                    .await
                    .map_err(|refused| CollectError::Refused(refused.to_string()))?;
                let renewal =
                    Renewal::new(self.schedule.as_ref(), *claim, self.environment.as_ref());
                let collect = Collect {
                    ports: &self.ports,
                    grace: self.settings.grace,
                    progress: &renewal,
                };
                collect
                    .run(claim.repository, self.environment.now())
                    .await
                    .map(Some)
            }
            Standing::Deleted => Ok(None),
            Standing::Gone => {
                self.schedule.forget(claim).await.map_err(failed)?;
                Ok(None)
            }
        }
    }
}
