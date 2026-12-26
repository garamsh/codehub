//! Where a landing meets what `main` changed since its base, found by comparing the folders of the
//! two at the paths the landing changes (ADR 0113): a folder both hold under one address is not
//! opened, whatever was landed between them.

use std::collections::BTreeMap;

use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::file::File;
use crate::domain::store::path::{Component, Path};
use crate::domain::store::tree::{Entry, Tree};
use crate::port::driven::index::derived_data::{DerivedData, DerivedDataError};

/// The file at a path in the base and on `main`, which differ; `None` where there is none.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Meeting {
    pub(crate) before: Option<File>,
    pub(crate) after: Option<File>,
}

/// One folder of the two sides, and the paths of the landing below it.
struct Level<'a> {
    folders: [Option<Address>; 2],
    depth: usize,
    paths: Vec<&'a Path>,
}

/// Those of `paths` whose file in the tree at the first of `roots`, the base's, is not the one in
/// the tree at the second, `main`'s.
pub(crate) async fn meetings<'a>(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    roots: [Option<Address>; 2],
    paths: impl Iterator<Item = &'a Path>,
) -> Result<BTreeMap<Path, Meeting>, DerivedDataError> {
    let mut met = BTreeMap::new();
    let mut levels = vec![Level {
        folders: roots,
        depth: 0,
        paths: paths.collect(),
    }];
    while let Some(Level {
        folders: [before, after],
        depth,
        paths,
    }) = levels.pop()
    {
        if before == after || paths.is_empty() {
            continue;
        }
        let before = folder(derived, repository, before).await?;
        let after = folder(derived, repository, after).await?;
        let mut below: BTreeMap<&Component, Vec<&Path>> = BTreeMap::new();
        for path in paths {
            let Some((name, deeper)) = path
                .components()
                .get(depth..)
                .and_then(<[Component]>::split_first)
            else {
                continue;
            };
            if deeper.is_empty() {
                let meeting = Meeting {
                    before: file(&before, name),
                    after: file(&after, name),
                };
                if meeting.before != meeting.after {
                    met.insert(path.clone(), meeting);
                }
            } else {
                below.entry(name).or_default().push(path);
            }
        }
        levels.extend(below.into_iter().map(|(name, paths)| Level {
            folders: [subfolder(&before, name), subfolder(&after, name)],
            depth: depth + 1,
            paths,
        }));
    }
    Ok(met)
}

/// The folder at `address`, and an empty one where there is none.
async fn folder(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    address: Option<Address>,
) -> Result<Tree, DerivedDataError> {
    match address {
        Some(address) => derived.tree(repository, address).await,
        None => Ok(Tree::default()),
    }
}

fn file(folder: &Tree, name: &Component) -> Option<File> {
    match folder.entries.get(name) {
        Some(Entry::File(file)) => Some(*file),
        Some(Entry::Directory(_)) | None => None,
    }
}

fn subfolder(folder: &Tree, name: &Component) -> Option<Address> {
    match folder.entries.get(name) {
        Some(Entry::Directory(address)) => Some(*address),
        Some(Entry::File(_)) | None => None,
    }
}
