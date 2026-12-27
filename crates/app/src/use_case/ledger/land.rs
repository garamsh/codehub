//! Landing: a staged draft rebased onto the current `main`, its tree derived, the commit written to
//! the store with all it carries (ADR 0113), and `main` advanced to it by compare-and-swap
//! (ADR 0012).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::future::Future;

use chunking::{ChunkList, WHOLE_FILE_MAX};
use tracing::Instrument;

use crate::domain::ledger::changeset::{Change, Changeset};
use crate::domain::ledger::merge::{self, FileVersion, Rebase};
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::derivation::{self, DerivationError, Step};
use crate::domain::store::file::File;
use crate::domain::store::path::Path;
use crate::domain::store::tree::{DeriveError, Tree, Trees};
use crate::domain::workspaces::draft::Draft;
use crate::observability;
use crate::port::driven::index::derived_data::DerivedData;
use crate::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use crate::port::driven::store::commits::{Commits, NewCommit};
use crate::port::driven::store::object_store::{ObjectStore, ObjectStoreError};
use crate::port::driving::workspaces::source_control::{LandError, Landing, PathConflict};
use crate::use_case::index::ancestry;
use crate::use_case::ledger::landing_attempts::LandingAttempts;
use crate::use_case::ledger::overlap::{Meeting, meetings};

/// Lands the staged draft `staged` of `repository` on its `main` and returns the landed
/// changeset's identifier. The changeset's author is the text of `author`: the identity the
/// draft's principal landed it as, or the server.
///
/// The draft's delta is rebased onto `main` as it is read; its parent becomes `main`, and `main`
/// advances to it only where it still points where it was read. Where `main` moved first, `main`
/// is read again and the same delta rebased onto it, up to `attempts` times in all (ADR 0036).
///
/// The commit is in the store before `main` moves to it, so a server that stops between the two
/// leaves `main` where it was, and a commit no ref reaches.
///
/// # Errors
///
/// [`LandError::Conflicts`] where the draft conflicts with what `main` changed since its base,
/// on any attempt, [`LandError::MainMoved`] where `main` moved before the compare-and-swap of
/// every attempt, and otherwise the failure of a port or of the tree derivation. Nothing moves
/// `main` on an error.
#[expect(
    clippy::too_many_arguments,
    reason = "the two callers each pass the ports and the landing once; a parameter struct would be built for one call"
)]
pub async fn land(
    objects: &dyn ObjectStore,
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    commits: &dyn Commits,
    repository: RepositoryId,
    author: &(impl Display + ?Sized),
    staged: Draft,
    landing: Landing,
    attempts: LandingAttempts,
) -> Result<Address, LandError> {
    land_judged(
        objects, log, derived, commits, repository, author, staged, landing, attempts, &Unjudged,
    )
    .await
}

/// What a landing must meet to land, judged on each attempt against what that attempt would land.
pub(crate) trait LandingJudge: Sync {
    /// Whether `changes`, the delta rebased onto `main`, may land on `main`; the attempt swaps to
    /// `main` alone, so what is judged is what lands.
    ///
    /// # Errors
    ///
    /// The [`LandError`] the landing is refused with.
    fn judge(
        &self,
        main: Option<Address>,
        changes: &BTreeMap<Path, Change>,
    ) -> impl Future<Output = Result<(), LandError>> + Send;
}

/// The judge that lets every landing land.
struct Unjudged;

impl LandingJudge for Unjudged {
    async fn judge(
        &self,
        _main: Option<Address>,
        _changes: &BTreeMap<Path, Change>,
    ) -> Result<(), LandError> {
        Ok(())
    }
}

/// [`land`], with each attempt's rebased delta judged by `judge` before anything is written
/// for it.
///
/// # Errors
///
/// Those of [`land`], and the error `judge` refuses an attempt with.
#[expect(
    clippy::too_many_arguments,
    reason = "land's arguments and the judge; a parameter struct would be built for two calls"
)]
pub(crate) async fn land_judged(
    objects: &dyn ObjectStore,
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    commits: &dyn Commits,
    repository: RepositoryId,
    author: &(impl Display + ?Sized),
    staged: Draft,
    landing: Landing,
    attempts: LandingAttempts,
    judge: &impl LandingJudge,
) -> Result<Address, LandError> {
    let mut moved = LandError::MainMoved { current: None };
    let mut lost = 0;
    for tried in 1..=attempts.get() {
        let span = tracing::info_span!("landing.attempt", attempt = tried);
        match attempt(
            objects, log, derived, commits, repository, author, &staged, &landing, judge,
        )
        .instrument(span)
        .await
        {
            Err(error @ LandError::MainMoved { .. }) => {
                lost += 1;
                moved = error;
            }
            result => {
                observability::landing_attempted(tried, lost);
                return result;
            }
        }
    }
    observability::landing_attempted(lost, lost);
    Err(moved)
}

/// One try at landing `staged`: rebase onto `main` as read now, judge, write, and swap.
#[expect(
    clippy::too_many_arguments,
    reason = "land_judged's arguments, passed once per attempt"
)]
async fn attempt(
    objects: &dyn ObjectStore,
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    commits: &dyn Commits,
    repository: RepositoryId,
    author: &(impl Display + ?Sized),
    staged: &Draft,
    landing: &Landing,
    judge: &impl LandingJudge,
) -> Result<Address, LandError> {
    let main = log
        .read_ref(repository, Ref::Main)
        .instrument(tracing::info_span!("landing.read_main"))
        .await?;
    let changes = rebase(
        objects,
        log,
        derived,
        repository,
        staged.base,
        main,
        staged.changes.clone(),
    )
    .instrument(tracing::info_span!("landing.rebase"))
    .await?;
    judge
        .judge(main, &changes)
        .instrument(tracing::info_span!("landing.judge"))
        .await?;
    let changeset = Changeset {
        parents: main.into_iter().collect(),
        author: author.to_string(),
        timestamp: landing.timestamp,
        message: landing.message.clone(),
        changes,
    };

    let added = added_objects(objects, repository, &changeset).await?;
    let commit = new_commit(log, derived, repository, &changeset, added)
        .instrument(tracing::info_span!("landing.derive_trees"))
        .await?;
    let id = commit.id();
    // The swap checks no hold, so the time it ends is not read.
    commits
        .write(repository, &commit)
        .instrument(tracing::info_span!("landing.append"))
        .await
        .map_err(ObjectStoreError::from)?;
    log.compare_and_swap(repository, Ref::Main, main, id)
        .instrument(tracing::info_span!("landing.swap"))
        .await
        .map_err(|error| match error {
            ChangesetLogError::RefMoved { current } => LandError::MainMoved { current },
            ChangesetLogError::NotFound(_)
            | ChangesetLogError::Encode(_)
            | ChangesetLogError::Backend(_) => LandError::Log(error),
        })?;
    Ok(id)
}

/// The landing's delta against `main`: unchanged where no path overlaps what `main` changed since
/// `base`, and merged where paths overlap. What `main` changed is the difference between the
/// folders of the two, whatever was landed and undone between them (ADR 0113).
pub(crate) async fn rebase(
    objects: &dyn ObjectStore,
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    base: Option<Address>,
    main: Option<Address>,
    landing: BTreeMap<Path, Change>,
) -> Result<BTreeMap<Path, Change>, LandError> {
    if base == main {
        return Ok(landing);
    }
    require_on_main(log, derived, repository, base, main).await?;
    let mut roots = [None, None];
    for (root, at) in roots.iter_mut().zip([base, main]) {
        if let Some(at) = at {
            *root = Some(derived.root(repository, at).await?);
        }
    }

    // Blobs are loaded only for the paths both sides change.
    let mut base_versions = BTreeMap::new();
    let mut ours = BTreeMap::new();
    let mut theirs = BTreeMap::new();
    for (path, Meeting { before, after }) in
        meetings(derived, repository, roots, landing.keys()).await?
    {
        let Some(change) = landing.get(&path) else {
            continue;
        };
        if let Some(file) = before {
            base_versions.insert(path.clone(), version(objects, repository, file).await?);
        }
        let main_change = after.map_or(Change::Deletion, Change::File);
        ours.insert(
            path.clone(),
            merge_change(objects, repository, main_change).await?,
        );
        theirs.insert(path, merge_change(objects, repository, *change).await?);
    }

    match merge::rebase(&base_versions, &ours, &theirs) {
        Ok(Rebase::Reparent) => Ok(landing),
        Ok(Rebase::Merge(merged)) => {
            let mut changes = landing;
            changes.retain(|path, _| !ours.contains_key(path));
            for (path, change) in merged {
                changes.insert(path, stored(objects, repository, change).await?);
            }
            Ok(changes)
        }
        Err(conflicts) => Err(LandError::Conflicts(
            conflicts
                .paths()
                .iter()
                .map(|(path, conflict)| (path.clone(), PathConflict::File(*conflict)))
                .collect(),
        )),
    }
}

/// Refuses a `base` that is neither `main` nor a first-parent ancestor of it.
async fn require_on_main(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    base: Option<Address>,
    main: Option<Address>,
) -> Result<(), LandError> {
    let Some(base) = base else { return Ok(()) };
    let Some(main) = main else {
        return Err(LandError::BaseNotOnMain);
    };
    match ancestry::is_first_parent_ancestor::<LandError>(log, derived, repository, base, main)
        .await
    {
        Ok(true) => Ok(()),
        Ok(false) => Err(LandError::BaseNotOnMain),
        // A base the log does not hold is not on main either.
        Err(LandError::Log(ChangesetLogError::NotFound(missing))) if missing == base => {
            Err(LandError::BaseNotOnMain)
        }
        Err(error) => Err(error),
    }
}

async fn version(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    file: File,
) -> Result<FileVersion, LandError> {
    Ok(FileVersion {
        kind: file.kind,
        chunked: file.chunked,
        content: objects.get(repository, file.content).await?,
    })
}

async fn merge_change(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    change: Change,
) -> Result<merge::Change, LandError> {
    Ok(match change {
        Change::Deletion => merge::Change::Delete,
        Change::File(file) => merge::Change::Write(version(objects, repository, file).await?),
    })
}

/// A merged change as a delta records it, its content stored in the object store.
async fn stored(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    change: merge::Change,
) -> Result<Change, LandError> {
    Ok(match change {
        merge::Change::Delete => Change::Deletion,
        merge::Change::Write(version) => {
            // A text merge can outgrow what one blob holds (ADR 0082).
            let cut = !version.chunked
                && u64::try_from(version.content.len()).is_ok_and(|size| size > WHOLE_FILE_MAX);
            let content = if cut {
                put_chunked(objects, repository, &version.content).await?
            } else {
                objects.put(repository, version.content).await?
            };
            Change::File(File {
                kind: version.kind,
                chunked: version.chunked || cut,
                content,
            })
        }
    })
}

/// Stores `bytes`, which are above what one blob holds, as chunks and returns the address of
/// their list.
async fn put_chunked(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    bytes: &[u8],
) -> Result<Address, ObjectStoreError> {
    let list =
        ChunkList::of(bytes).map_err(|error| ObjectStoreError::Backend(error.to_string()))?;
    let mut rest = bytes;
    for chunk in list.chunks() {
        // The lengths add up to the length of `bytes`, which was cut to make them.
        let (head, tail) = rest.split_at(rest.len().min(chunk.length as usize));
        objects.put(repository, head.to_vec()).await?;
        rest = tail;
    }
    objects.put(repository, list.encode()).await
}

/// Every object of the files `changeset` writes: their contents, and the chunks of the chunked ones.
pub(crate) async fn added_objects(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    changeset: &Changeset,
) -> Result<Vec<Address>, ObjectStoreError> {
    let mut added = BTreeSet::new();
    for file in changeset.files() {
        added.insert(file.content);
        if file.chunked {
            let bytes = objects.get(repository, file.content).await?;
            let list = ChunkList::decode(&bytes).map_err(|error| {
                ObjectStoreError::Backend(format!("chunk list {}: {error}", file.content))
            })?;
            let chunks = list.chunks().iter();
            added.extend(chunks.map(|chunk| Address::from_digest(chunk.digest)));
        }
    }
    Ok(added.into_iter().collect())
}

/// `changeset` as the store takes it: with the trees derived for it and its skip list entry.
/// `adds` are the objects of the files it writes.
pub(crate) async fn new_commit(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    changeset: &Changeset,
    adds: Vec<Address>,
) -> Result<NewCommit, LandError> {
    let trees = derive_trees(derived, repository, changeset).await?;
    let parent = changeset.parents.first().copied();
    let skip = ancestry::entry_on::<LandError>(log, derived, repository, parent).await?;
    Ok(NewCommit {
        encoding: changeset.encode()?,
        root: trees.value,
        folders: trees.objects,
        skip,
        adds,
    })
}

/// Derives `changeset`'s trees, loading each tree the derivation asks for.
pub(crate) async fn derive_trees(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    changeset: &Changeset,
) -> Result<Step<Address, Tree>, LandError> {
    let mut roots = Vec::with_capacity(changeset.parents.len());
    for parent in &changeset.parents {
        roots.push(derived.root(repository, *parent).await?);
    }
    let mut known = BTreeMap::new();
    loop {
        match derivation::derive(&Trees { known: &known }, changeset, &roots) {
            Ok(step) => return Ok(step),
            Err(DerivationError::Step(DeriveError::MissingTree(address))) => {
                let tree = derived.tree(repository, address).await?;
                known.insert(address, tree);
            }
            // ADR 0019: a file left where a directory is, or under a file, conflicts on the path
            // holding the file.
            Err(DerivationError::Step(
                DeriveError::IsADirectory(path) | DeriveError::NotADirectory(path),
            )) => {
                return Err(LandError::Conflicts(BTreeMap::from([(
                    path,
                    PathConflict::FileAgainstDirectory,
                )])));
            }
            Err(
                error @ (DerivationError::ParentCount { .. }
                | DerivationError::Step(DeriveError::NotFound(_) | DeriveError::Encode(_))),
            ) => return Err(LandError::Tree(error)),
        }
    }
}
