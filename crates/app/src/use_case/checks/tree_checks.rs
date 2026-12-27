//! The checks a tree defines: its files walked once, its check files found and read, and each
//! check's dependencies, the files its inputs select and the results of the checks it needs
//! (ADR 0049). [`resolve`] decides them for a landed tree and for a draft's rebased files alike,
//! and the plan of a draft and the queueing of a landing both key through [`Dependencies::key`],
//! so they compute one key.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;

use crate::domain::checks::check::{CheckDefinition, CheckKey, Need, needs_fault};
use crate::domain::checks::job::Needs;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::file::{File, FileKind};
use crate::domain::store::path::{Path, PathError, Prefix};
use crate::domain::store::tree::{Entry, Tree};
use crate::port::driven::checks::check_definitions::CheckDefinitions;
use crate::port::driven::index::derived_data::{DerivedData, DerivedDataError};
use crate::port::driven::store::object_store::{ObjectStore, ObjectStoreError};

/// Every file of the tree at `root`, by its path from the root; where `only` is a check, the files
/// it reads, reading no tree its inputs cannot reach. `read` returns the tree stored under an
/// address, and `invalid` turns a path no file can have into the caller's error.
pub(crate) async fn walk_files<E, R, F>(
    root: Address,
    read: R,
    invalid: fn(PathError) -> E,
    only: Option<&CheckDefinition>,
) -> Result<BTreeMap<Path, File>, E>
where
    R: Fn(Address) -> F,
    F: Future<Output = Result<Tree, E>>,
{
    let mut files = BTreeMap::new();
    let mut pending = vec![(Vec::new(), root)];
    while let Some((directory, address)) = pending.pop() {
        for (name, entry) in read(address).await?.entries {
            let mut components = directory.clone();
            components.push(name);
            match entry {
                Entry::Directory(subtree) => {
                    if only.is_none_or(|check| check.may_read_below(&components)) {
                        pending.push((components, subtree));
                    }
                }
                Entry::File(file) => {
                    let path = Path::new(components).map_err(invalid)?;
                    if only.is_none_or(|check| check.reads(&path)) {
                        files.insert(path, file);
                    }
                }
            }
        }
    }
    Ok(files)
}

/// Every file of the changeset tree at `root`, by path.
///
/// # Errors
///
/// The failure of derived data.
pub(crate) async fn tree_files(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    root: Address,
) -> Result<BTreeMap<Path, File>, DerivedDataError> {
    walk_files(
        root,
        |address| derived.tree(repository, address),
        |error| DerivedDataError::Backend(error.to_string()),
        None,
    )
    .await
}

/// What a check depends on (ADR 0049): the files its inputs select in the changeset, and the key
/// and output tree of each check it needs. Its key covers it, and a claim grants it.
#[derive(Debug)]
pub(crate) struct Dependencies {
    /// The files the check's input patterns select, by path.
    pub inputs: BTreeMap<Path, File>,
    /// The key and output tree of each check it needs, in the order of its `needs`.
    pub needed: Vec<(CheckKey, Address)>,
}

impl Dependencies {
    /// The key of `check`, the check these are the dependencies of. The key covers the mode and
    /// the content of each input (ADR 0112), not how the content is stored.
    pub(crate) fn key(&self, check: &CheckDefinition) -> CheckKey {
        let inputs: Vec<(Path, FileKind, Address)> = self
            .inputs
            .iter()
            .map(|(path, file)| (path.clone(), file.kind, file.content))
            .collect();
        CheckKey::new(check, &inputs, &self.needed)
    }
}

/// Where the dependencies of a check stand.
#[derive(Debug)]
pub(crate) enum Resolved {
    /// A check it needs has not ended.
    Waiting,
    /// A check it needs did not pass, so it is not run.
    Skipped,
    /// Every check it needs passed.
    Ready(Dependencies),
}

/// Where the files of a tree come from.
pub(crate) enum Files<'a> {
    /// The changeset tree at `root` of `repository`, read through derived data.
    Landed {
        derived: &'a dyn DerivedData,
        repository: RepositoryId,
        root: Address,
    },
    /// A draft's rebased files, by path, held in memory.
    Rebased(&'a BTreeMap<Path, File>),
}

impl Files<'_> {
    /// The files `check` reads, by path: a landed tree is read only below the directories its
    /// inputs can reach.
    async fn selected(
        &self,
        check: &CheckDefinition,
    ) -> Result<BTreeMap<Path, File>, DerivedDataError> {
        match self {
            Self::Landed {
                derived,
                repository,
                root,
            } => {
                walk_files(
                    *root,
                    |address| derived.tree(*repository, address),
                    |error| DerivedDataError::Backend(error.to_string()),
                    Some(check),
                )
                .await
            }
            Self::Rebased(files) => Ok(files
                .iter()
                .filter(|(path, _)| check.reads(path))
                .map(|(path, file)| (path.clone(), *file))
                .collect()),
        }
    }
}

/// The dependencies of `check` in `files`, given where `needs` says the checks it needs stand: the
/// one place that decides them, for the key of a queued job, the grant of a claimed one and the
/// key of a planned check.
///
/// # Errors
///
/// The failure of derived data.
pub(crate) async fn resolve(
    files: &Files<'_>,
    check: &CheckDefinition,
    needs: Needs,
) -> Result<Resolved, DerivedDataError> {
    let needed = match needs {
        Needs::Waiting => return Ok(Resolved::Waiting),
        Needs::Skipped => return Ok(Resolved::Skipped),
        Needs::Passed(needed) => needed,
    };
    let inputs = files.selected(check).await?;
    Ok(Resolved::Ready(Dependencies { inputs, needed }))
}

/// The check definitions of a tree could not be read.
#[derive(Debug)]
pub(crate) enum DefinitionsError {
    /// The object store failed.
    Objects(ObjectStoreError),
    /// A check file cannot be parsed, or the checks name each other wrongly.
    Unreadable(Unreadable),
}

impl From<ObjectStoreError> for DefinitionsError {
    fn from(error: ObjectStoreError) -> Self {
        Self::Objects(error)
    }
}

/// The folder whose check definitions are at fault, and what is wrong with them.
#[derive(Debug)]
pub(crate) struct Unreadable {
    pub folder: Prefix,
    pub reason: String,
}

/// The checks each check file of the tree `files` defines, by its folder, each file read on its
/// own: a file that cannot be parsed defines none and is left out, and no check's needs are
/// resolved. Where `only` is given, only the files of those folders are read.
///
/// # Errors
///
/// The failure of the object store.
pub(crate) async fn definitions_by_folder(
    objects: &dyn ObjectStore,
    reader: &dyn CheckDefinitions,
    repository: RepositoryId,
    files: &BTreeMap<Path, File>,
    only: Option<&BTreeSet<Prefix>>,
) -> Result<BTreeMap<Prefix, Vec<CheckDefinition>>, ObjectStoreError> {
    let file = reader.file();
    let mut definitions = BTreeMap::new();
    for (path, found) in files {
        let Some(folder) = path.components().strip_suffix(file.components()) else {
            continue;
        };
        let folder = Prefix::new(folder.to_vec());
        if only.is_some_and(|only| !only.contains(&folder)) {
            continue;
        }
        let bytes = objects.get(repository, found.content).await?;
        if let Ok(read) = reader.parse(&folder, &bytes) {
            definitions.insert(folder, read);
        }
    }
    Ok(definitions)
}

/// The check file of every folder of the tree `files`, by the folder.
fn check_files(
    reader: &dyn CheckDefinitions,
    files: &BTreeMap<Path, File>,
) -> BTreeMap<Prefix, Address> {
    let file = reader.file();
    files
        .iter()
        .filter_map(|(path, found)| {
            let folder = path.components().strip_suffix(file.components())?;
            Some((Prefix::new(folder.to_vec()), found.content))
        })
        .collect()
}

/// Every folder of the tree `files` whose check definitions cannot be read, with what is wrong:
/// each check file that cannot be parsed, and each folder whose checks name others wrongly. A need
/// of a check of a folder already at fault is not a second fault.
///
/// # Errors
///
/// The failure of the object store.
pub(crate) async fn unreadable_folders(
    objects: &dyn ObjectStore,
    reader: &dyn CheckDefinitions,
    repository: RepositoryId,
    files: &BTreeMap<Path, File>,
) -> Result<BTreeMap<Prefix, String>, ObjectStoreError> {
    let mut faults = BTreeMap::new();
    let mut definitions = Vec::new();
    for (folder, content) in check_files(reader, files) {
        let bytes = objects.get(repository, content).await?;
        match reader.parse(&folder, &bytes) {
            Ok(read) => definitions.extend(read),
            Err(error) => {
                faults.insert(folder, error.to_string());
            }
        }
    }
    // Each round puts one more folder at fault and leaves its definitions out of the next.
    loop {
        let readable: Vec<CheckDefinition> = definitions
            .iter()
            .filter(|check| !faults.contains_key(&check.folder))
            .cloned()
            .map(|mut check| {
                check.needs.retain(|need| match need {
                    Need::Sibling(_) => true,
                    Need::Elsewhere { folder, .. } => !faults.contains_key(folder),
                });
                check
            })
            .collect();
        let Some(fault) = needs_fault(&readable) else {
            return Ok(faults);
        };
        faults.insert(fault.check().folder.clone(), fault.to_string());
    }
}

/// The checks the tree `files` defines, read from the check file of every folder, a folder before
/// the folders under it.
///
/// # Errors
///
/// [`DefinitionsError::Objects`] where a check file cannot be fetched, and
/// [`DefinitionsError::Unreadable`] where one cannot be parsed or the checks name each other
/// wrongly.
pub(crate) async fn read_definitions(
    objects: &dyn ObjectStore,
    reader: &dyn CheckDefinitions,
    repository: RepositoryId,
    files: &BTreeMap<Path, File>,
) -> Result<Vec<CheckDefinition>, DefinitionsError> {
    let mut definitions = Vec::new();
    for (folder, content) in check_files(reader, files) {
        let bytes = objects.get(repository, content).await?;
        match reader.parse(&folder, &bytes) {
            Ok(read) => definitions.extend(read),
            Err(error) => {
                return Err(DefinitionsError::Unreadable(Unreadable {
                    folder,
                    reason: error.to_string(),
                }));
            }
        }
    }
    if let Some(fault) = needs_fault(&definitions) {
        return Err(DefinitionsError::Unreadable(Unreadable {
            folder: fault.check().folder.clone(),
            reason: fault.to_string(),
        }));
    }
    Ok(definitions)
}
