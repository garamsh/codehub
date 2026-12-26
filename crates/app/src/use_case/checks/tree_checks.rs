//! The checks a tree defines: its files walked once, its check files found and read, and each
//! check's dependencies, the files its inputs select and the results of the checks it needs
//! (ADR 0049). [`resolve`] decides them for a landed tree and for a draft's rebased files alike,
//! and the plan of a draft and the queueing of a landing both key through [`Dependencies::key`],
//! so they compute one key.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;

use crate::domain::checks::check::{CheckDefinition, CheckKey, needs_fault};
use crate::domain::checks::job::Needs;
use crate::domain::source::address::Address;
use crate::domain::source::file::{File, FileKind};
use crate::domain::source::path::{Path, PathError, Prefix};
use crate::domain::source::tree::{Entry, Tree};
use crate::domain::tenancy::repository::RepositoryId;
use crate::port::driven::checks::check_definitions::CheckDefinitions;
use crate::port::driven::source::derived_data::{DerivedData, DerivedDataError};
use crate::port::driven::source::object_store::{ObjectStore, ObjectStoreError};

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
    let file = reader.file();
    let mut found: BTreeMap<Prefix, Address> = BTreeMap::new();
    for (path, found_file) in files {
        if let Some(folder) = path.components().strip_suffix(file.components()) {
            found.insert(Prefix::new(folder.to_vec()), found_file.content);
        }
    }
    let mut definitions = Vec::new();
    for (folder, content) in found {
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
