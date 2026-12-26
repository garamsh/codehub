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
use crate::use_case::index::list_files::files_under;
use crate::use_case::organisation::{allowed, allowed_paths};

/// How many changesets are read from the log at once while walking.
const BATCH: usize = 100;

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

/// The changeset `id`, told who made it, when and why where the reader may read a path it changes.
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
    let shown = match readable.allowed(changeset.changes.keys()).await? {
        None => true,
        Some(allowed) => !allowed.is_empty(),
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
/// `under` covers which the reader may read, and where the next page starts. At most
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
        let touched: Vec<&Path> = batch
            .iter()
            .flat_map(|(_, changeset)| changeset.changes.keys())
            .filter(|path| under.covers(path))
            .collect();
        let allowed = readable.allowed(touched).await?;
        for (id, changeset) in batch {
            if changesets.len() >= limit {
                next = Some(id);
                break;
            }
            let mut touched = changeset.changes.keys().filter(|path| under.covers(path));
            let shown = match &allowed {
                None => under.components().is_empty() || touched.next().is_some(),
                Some(allowed) => touched.any(|path| allowed.contains(path)),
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
/// A file is shown where the reader may read it, and a folder where it may read the folder's path
/// or a file under it.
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

/// The entries of `tree`, the folder at `folder`, that the reader is shown.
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
    let mut paths = BTreeMap::new();
    for name in tree.entries.keys() {
        if let Some(path) = entry_path(folder, name) {
            paths.insert(name.clone(), path);
        }
    }
    let Some(allowed) = readable.allowed(paths.values()).await? else {
        return Ok(tree.entries);
    };
    // A folder whose own path is denied is shown where a file under it may be read (ADR 0064).
    let mut below = Vec::new();
    for (name, entry) in &tree.entries {
        if let (Entry::Directory(address), Some(path)) = (entry, paths.get(name))
            && !allowed.contains(path)
        {
            for (file, _) in files_under(derived, repository, *address, &Prefix::whole()).await? {
                let mut components = path.components().to_vec();
                components.extend(file.components().iter().cloned());
                if let Ok(full) = Path::new(components) {
                    below.push((name.clone(), full));
                }
            }
        }
    }
    let allowed_below = readable
        .allowed(below.iter().map(|(_, path)| path))
        .await?
        .unwrap_or_default();
    let folders_shown: BTreeSet<&Component> = below
        .iter()
        .filter(|(_, path)| allowed_below.contains(path))
        .map(|(name, _)| name)
        .collect();
    let shown: BTreeSet<Component> = tree
        .entries
        .keys()
        .filter(|name| {
            paths.get(*name).is_some_and(|path| allowed.contains(path))
                || folders_shown.contains(name)
        })
        .cloned()
        .collect();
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
        let looked_for: Vec<&Path> = batch
            .iter()
            .flat_map(|(_, changeset)| changeset.changes.keys())
            .filter(|path| {
                entry_of(path, folder, entries).is_some_and(|name| !found.contains_key(name))
            })
            .collect();
        let allowed = readable.allowed(looked_for).await?;
        for (changeset_id, changeset) in batch {
            let names: BTreeSet<&Component> = changeset
                .changes
                .keys()
                .filter(|path| {
                    allowed
                        .as_ref()
                        .is_none_or(|allowed| allowed.contains(*path))
                })
                .filter_map(|path| entry_of(path, folder, entries))
                .filter(|name| !found.contains_key(*name))
                .collect();
            if names.is_empty() {
                continue;
            }
            let about = About::of(&changeset);
            for name in names {
                found.insert(
                    name.clone(),
                    LastChange {
                        changeset: changeset_id,
                        about: about.clone(),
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
