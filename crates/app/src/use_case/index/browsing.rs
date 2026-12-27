//! Browsing a repository's changesets: one changeset, a page of a first-parent history, a folder's
//! entries with the changeset that last changed each, and the files two trees differ in. What the
//! reader may not read is left out with nothing to tell it is there (ADR 0064, ADR 0112).

use std::collections::{BTreeMap, BTreeSet};

use crate::domain::index::browsing::{
    About, ChangesetInfo, ChangesetPage, EntryKind, FolderEntry, LastChange, WALK_LIMIT,
};
use crate::domain::ledger::changeset::Changeset;
use crate::domain::organisation::name::{OrganisationName, RepositoryName};
use crate::domain::organisation::principal::Caller;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::file::File;
use crate::domain::store::path::{Component, Path, Prefix};
use crate::domain::store::tree::{Entry, Tree};
use crate::port::driven::index::derived_data::{DerivedData, DerivedDataError};
use crate::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError};
use crate::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, Resource,
};
use crate::port::driven::organisation::membership::Access;
use crate::port::driving::organisation::AccessError;
use crate::use_case::organisation::{allowed, allowed_paths};

/// How many changesets are read from the log at once while walking.
const BATCH: usize = 100;

/// How many paths one question asks about while looking for the first the reader may read.
const QUESTION: usize = 100;

/// What a caller may read of one repository.
pub(crate) enum Readable<'a> {
    /// The repository's whole contents (ADR 0123).
    Everything,
    /// The paths the decision allows.
    Paths {
        authorisation: &'a dyn AuthorisationDecision,
        caller: &'a Caller,
        organisation: &'a OrganisationName,
        name: &'a RepositoryName,
        repository: RepositoryId,
    },
}

impl<'a> Readable<'a> {
    /// What `caller` may read of `repository`, asking once whether it may read the whole contents.
    ///
    /// # Errors
    ///
    /// [`AccessError`] where the decision fails.
    pub(crate) async fn of(
        authorisation: &'a dyn AuthorisationDecision,
        caller: &'a Caller,
        organisation: &'a OrganisationName,
        name: &'a RepositoryName,
        repository: RepositoryId,
    ) -> Result<Self, AccessError> {
        let contents = Resource::Contents {
            organisation: organisation.clone(),
            name: name.clone(),
            repository,
        };
        if allowed(authorisation, caller, Action::Read, &contents).await? {
            Ok(Self::Everything)
        } else {
            Ok(Self::Paths {
                authorisation,
                caller,
                organisation,
                name,
                repository,
            })
        }
    }

    /// Those of `paths` the caller may read, asking at most once; `None` for every one of them.
    ///
    /// # Errors
    ///
    /// [`AccessError`] where the decision fails.
    async fn allowed<'p>(
        &self,
        paths: impl IntoIterator<Item = &'p Path>,
    ) -> Result<Option<BTreeSet<Path>>, AccessError> {
        match self {
            Self::Everything => Ok(None),
            Self::Paths {
                authorisation,
                caller,
                organisation,
                name,
                repository,
            } => {
                let paths: BTreeSet<&Path> = paths.into_iter().collect();
                if paths.is_empty() {
                    return Ok(Some(BTreeSet::new()));
                }
                Ok(Some(
                    allowed_paths(
                        *authorisation,
                        caller,
                        organisation,
                        name,
                        *repository,
                        Access::Read,
                        paths,
                    )
                    .await?,
                ))
            }
        }
    }

    /// For each key among `candidates`, the value of its first candidate whose path the caller may
    /// read. Asks about [`QUESTION`] paths at a time and none of a key already found, so what one
    /// readable path settles costs one question, however many paths follow it.
    ///
    /// # Errors
    ///
    /// [`AccessError`] where the decision fails.
    async fn first_allowed<K: Ord, V>(
        &self,
        candidates: Vec<(K, V, &Path)>,
    ) -> Result<BTreeMap<K, V>, AccessError> {
        let mut candidates = candidates.into_iter();
        let mut found = BTreeMap::new();
        loop {
            let question: Vec<(K, V, &Path)> = candidates
                .by_ref()
                .filter(|(key, _, _)| !found.contains_key(key))
                .take(QUESTION)
                .collect();
            if question.is_empty() {
                return Ok(found);
            }
            let allowed = self
                .allowed(question.iter().map(|(_, _, path)| *path))
                .await?;
            for (key, value, path) in question {
                if allowed
                    .as_ref()
                    .is_none_or(|allowed| allowed.contains(path))
                {
                    found.entry(key).or_insert(value);
                }
            }
        }
    }

    /// Those of `paths` the caller may read, asking at most once.
    ///
    /// # Errors
    ///
    /// [`AccessError`] where the decision fails.
    pub(crate) async fn filter(&self, paths: Vec<Path>) -> Result<Vec<Path>, AccessError> {
        Ok(match self.allowed(&paths).await? {
            None => paths,
            Some(allowed) => paths
                .into_iter()
                .filter(|path| allowed.contains(path))
                .collect(),
        })
    }
}

/// The changeset `id`, told who made it, when and why where the reader may read a path it changes,
/// and one that changes none only where it may read the whole repository: to another, that it
/// changes none would say what `main` held where it was landed.
///
/// # Errors
///
/// The failure of the log, [`ChangesetLogError::NotFound`] for an unknown changeset, or of the
/// decision.
pub(crate) async fn changeset_info<E>(
    log: &dyn ChangesetLog,
    readable: &Readable<'_>,
    repository: RepositoryId,
    id: Address,
) -> Result<ChangesetInfo, E>
where
    E: From<ChangesetLogError> + From<AccessError>,
{
    let changeset = log.get(repository, id).await?;
    let paths = changeset
        .changes
        .keys()
        .map(|path| ((), (), path))
        .collect();
    let shown = if changeset.changes.is_empty() {
        matches!(readable, Readable::Everything)
    } else {
        !readable.first_allowed(paths).await?.is_empty()
    };
    Ok(info(id, changeset, shown))
}

fn info(id: Address, changeset: Changeset, shown: bool) -> ChangesetInfo {
    ChangesetInfo {
        id,
        about: shown.then(|| About::of(&changeset)),
        parents: changeset.parents,
    }
}

/// Up to `limit` changesets from `from` along first parents, newest first, that change a path
/// `under` covers which the reader may read, and where the next page starts. A changeset that
/// changes no path is among them where `under` covers every path and the reader may read the whole
/// repository. At most
/// [`WALK_LIMIT`] changesets are read, so a page may hold fewer than `limit` and go on.
///
/// # Errors
///
/// The failure of the log, [`ChangesetLogError::NotFound`] for an unknown changeset, or of the
/// decision.
pub(crate) async fn changesets<E>(
    log: &dyn ChangesetLog,
    readable: &Readable<'_>,
    repository: RepositoryId,
    from: Address,
    under: &Prefix,
    limit: usize,
) -> Result<ChangesetPage, E>
where
    E: From<ChangesetLogError> + From<AccessError>,
{
    let mut changesets = Vec::new();
    let mut next = Some(from);
    let mut read = 0;
    while let Some(head) = next {
        if changesets.len() >= limit || read >= WALK_LIMIT {
            break;
        }
        let batch = log
            .first_parents(repository, head, BATCH.min(WALK_LIMIT - read))
            .await?;
        read += batch.len();
        next = batch
            .last()
            .and_then(|(_, changeset)| changeset.parents.first().copied());
        let touched = batch.iter().enumerate().flat_map(|(at, (_, changeset))| {
            changeset
                .changes
                .keys()
                .filter(|path| under.covers(path))
                .map(move |path| (at, (), path))
        });
        let touched = touched.collect();
        let visible = readable.first_allowed(touched).await?;
        for (at, (id, changeset)) in batch.into_iter().enumerate() {
            if changesets.len() >= limit {
                next = Some(id);
                break;
            }
            let shown = if changeset.changes.is_empty() {
                under.components().is_empty() && matches!(readable, Readable::Everything)
            } else {
                visible.contains_key(&at)
            };
            if shown {
                changesets.push(info(id, changeset, true));
            }
        }
    }
    Ok(ChangesetPage { changesets, next })
}

/// The entries of the folder `folder` in the changeset `id` that the reader is shown, in name
/// order, each with the changeset that last changed it; none where `folder` is no folder there.
/// A file is shown where the reader may read it, and a folder where it may read a file under it.
///
/// # Errors
///
/// The failure of a port, [`DerivedDataError::NotFound`] for a changeset with no tree, or of the
/// decision.
pub(crate) async fn folder<E>(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    readable: &Readable<'_>,
    repository: RepositoryId,
    id: Address,
    folder: &Prefix,
) -> Result<Vec<FolderEntry>, E>
where
    E: From<ChangesetLogError> + From<DerivedDataError> + From<AccessError>,
{
    let root = derived.root(repository, id).await?;
    let Some(tree) = tree_at(derived, repository, root, folder).await? else {
        return Ok(Vec::new());
    };
    let shown = shown_entries::<E>(derived, readable, repository, folder, tree).await?;
    let mut last = last_changes::<E>(log, readable, repository, id, folder, &shown).await?;
    Ok(shown
        .into_iter()
        .map(|(name, entry)| FolderEntry {
            last: last.remove(&name),
            kind: match entry {
                Entry::Directory(_) => EntryKind::Folder,
                Entry::File(file) => EntryKind::File(file.kind),
            },
            name,
        })
        .collect())
}

/// The tree of the folder at `folder` under `root`; `None` where a file or nothing is there.
async fn tree_at(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    root: Address,
    folder: &Prefix,
) -> Result<Option<Tree>, DerivedDataError> {
    let mut tree = derived.tree(repository, root).await?;
    for component in folder.components() {
        match tree.entries.get(component) {
            Some(Entry::Directory(address)) => tree = derived.tree(repository, *address).await?,
            Some(Entry::File(_)) | None => return Ok(None),
        }
    }
    Ok(Some(tree))
}

/// The path of the entry `name` of `folder`.
fn entry_path(folder: &Prefix, name: &Component) -> Option<Path> {
    let mut components = folder.components().to_vec();
    components.push(name.clone());
    Path::new(components).ok()
}

/// The files at and under one entry, their trees read as the walk reaches them.
struct FilesUnder {
    pending: Vec<(Vec<Component>, Entry)>,
}

impl FilesUnder {
    /// The files under the folder at `path` whose tree is `address`.
    fn folder(path: Path, address: Address) -> Self {
        Self {
            pending: vec![(path.components().to_vec(), Entry::Directory(address))],
        }
    }

    /// The next file's path, in name order.
    async fn next(
        &mut self,
        derived: &dyn DerivedData,
        repository: RepositoryId,
    ) -> Result<Option<Path>, DerivedDataError> {
        while let Some((components, entry)) = self.pending.pop() {
            match entry {
                Entry::File(_) => {
                    if let Ok(path) = Path::new(components) {
                        return Ok(Some(path));
                    }
                }
                Entry::Directory(address) => {
                    let tree = derived.tree(repository, address).await?;
                    for (name, entry) in tree.entries.into_iter().rev() {
                        let mut child = components.clone();
                        child.push(name);
                        self.pending.push((child, entry));
                    }
                }
            }
        }
        Ok(None)
    }
}

/// Adds to `shown` the entry of each of `question` whose path the reader may read, asking once.
async fn ask_of_entries(
    readable: &Readable<'_>,
    question: &mut Vec<(Component, Path)>,
    shown: &mut BTreeSet<Component>,
) -> Result<(), AccessError> {
    let allowed = readable
        .allowed(question.iter().map(|(_, path)| path))
        .await?;
    for (name, path) in question.drain(..) {
        if allowed
            .as_ref()
            .is_none_or(|allowed| allowed.contains(&path))
        {
            shown.insert(name);
        }
    }
    Ok(())
}

/// The entries of `tree`, the folder at `folder`, that the reader is shown: a file it may read,
/// and a folder holding one. A folder's own path is not asked about, since what may be read at it
/// says nothing of what is under it. Each file and the first file of each folder are asked about
/// at once; the further files of the folders that refused are asked about [`QUESTION`] at a time,
/// until one of a folder's is allowed.
async fn shown_entries<E>(
    derived: &dyn DerivedData,
    readable: &Readable<'_>,
    repository: RepositoryId,
    folder: &Prefix,
    tree: Tree,
) -> Result<BTreeMap<Component, Entry>, E>
where
    E: From<DerivedDataError> + From<AccessError>,
{
    if matches!(readable, Readable::Everything) {
        return Ok(tree.entries);
    }
    let mut question = Vec::new();
    let mut folders = Vec::new();
    for (name, entry) in &tree.entries {
        let Some(path) = entry_path(folder, name) else {
            continue;
        };
        match entry {
            Entry::File(_) => question.push((name.clone(), path)),
            Entry::Directory(address) => {
                let mut files = FilesUnder::folder(path, *address);
                if let Some(first) = files.next(derived, repository).await? {
                    question.push((name.clone(), first));
                    folders.push((name, files));
                }
            }
        }
    }
    let mut shown = BTreeSet::new();
    ask_of_entries(readable, &mut question, &mut shown).await?;
    for (name, mut files) in folders {
        while !shown.contains(name) {
            let Some(path) = files.next(derived, repository).await? else {
                break;
            };
            question.push((name.clone(), path));
            if question.len() == QUESTION {
                ask_of_entries(readable, &mut question, &mut shown).await?;
            }
        }
    }
    ask_of_entries(readable, &mut question, &mut shown).await?;
    Ok(tree
        .entries
        .into_iter()
        .filter(|(name, _)| shown.contains(name))
        .collect())
}

/// The newest changeset from `id` along first parents, within [`WALK_LIMIT`], that changed a path
/// the reader may read at or under each of `entries` of `folder`.
async fn last_changes<E>(
    log: &dyn ChangesetLog,
    readable: &Readable<'_>,
    repository: RepositoryId,
    id: Address,
    folder: &Prefix,
    entries: &BTreeMap<Component, Entry>,
) -> Result<BTreeMap<Component, LastChange>, E>
where
    E: From<ChangesetLogError> + From<AccessError>,
{
    let mut found = BTreeMap::new();
    let mut next = Some(id);
    let mut read = 0;
    while let Some(head) = next {
        if found.len() >= entries.len() || read >= WALK_LIMIT {
            break;
        }
        let batch = log
            .first_parents(repository, head, BATCH.min(WALK_LIMIT - read))
            .await?;
        read += batch.len();
        next = batch
            .last()
            .and_then(|(_, changeset)| changeset.parents.first().copied());
        let candidates = batch.iter().enumerate().flat_map(|(at, (_, changeset))| {
            changeset.changes.keys().filter_map(move |path| {
                entry_of(path, folder, entries).map(|name| (name, at, path))
            })
        });
        // Newest first, so the first the reader may read of an entry is its last change.
        let newest = readable
            .first_allowed(
                candidates
                    .filter(|(name, _, _)| !found.contains_key(*name))
                    .collect(),
            )
            .await?;
        for (name, at) in newest {
            if let Some((changeset_id, changeset)) = batch.get(at) {
                found.insert(
                    name.clone(),
                    LastChange {
                        changeset: *changeset_id,
                        about: About::of(changeset),
                    },
                );
            }
        }
    }
    Ok(found)
}

/// The entry of `entries`, the folder at `folder`, that `path` is at or under.
fn entry_of<'p>(
    path: &'p Path,
    folder: &Prefix,
    entries: &BTreeMap<Component, Entry>,
) -> Option<&'p Component> {
    path.components()
        .get(folder.components().len())
        .filter(|name| folder.covers(path) && entries.contains_key(*name))
}

/// A file two trees differ in: what each holds at its path.
pub(crate) struct ChangedFile {
    /// The path.
    pub(crate) path: Path,
    /// The file the earlier tree holds there.
    pub(crate) before: Option<File>,
    /// The file the later tree holds there.
    pub(crate) after: Option<File>,
}

/// Every file the tree `after` differs from `before` in, none standing for the empty tree, in path
/// order. Equal folders are skipped without being read (ADR 0112).
///
/// # Errors
///
/// The failure of the derived data, [`DerivedDataError::NotFound`] where a tree is missing.
pub(crate) async fn changed_files(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    before: Option<Address>,
    after: Address,
) -> Result<Vec<ChangedFile>, DerivedDataError> {
    let mut changed = Vec::new();
    let mut pending = vec![(
        Vec::new(),
        before.map(Entry::Directory),
        Some(Entry::Directory(after)),
    )];
    while let Some((components, before, after)) = pending.pop() {
        if before == after {
            continue;
        }
        let file = |entry: Option<Entry>| match entry {
            Some(Entry::File(file)) => Some(file),
            Some(Entry::Directory(_)) | None => None,
        };
        let (before_file, after_file) = (file(before), file(after));
        if (before_file.is_some() || after_file.is_some())
            && let Ok(path) = Path::new(components.clone())
        {
            changed.push(ChangedFile {
                path,
                before: before_file,
                after: after_file,
            });
        }
        let before_entries = entries(derived, repository, before).await?;
        let after_entries = entries(derived, repository, after).await?;
        let names: BTreeSet<&Component> =
            before_entries.keys().chain(after_entries.keys()).collect();
        for name in names {
            let mut child = components.clone();
            child.push(name.clone());
            pending.push((
                child,
                before_entries.get(name).copied(),
                after_entries.get(name).copied(),
            ));
        }
    }
    changed.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(changed)
}

/// The entries of `entry` where it is a folder; none otherwise.
async fn entries(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    entry: Option<Entry>,
) -> Result<BTreeMap<Component, Entry>, DerivedDataError> {
    match entry {
        Some(Entry::Directory(address)) => Ok(derived.tree(repository, address).await?.entries),
        Some(Entry::File(_)) | None => Ok(BTreeMap::new()),
    }
}
