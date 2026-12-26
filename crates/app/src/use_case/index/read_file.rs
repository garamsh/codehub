//! Reading a file at `main`: its kind and a grant to download its content.

use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::file::File;
use crate::domain::store::path::Path;
use crate::domain::store::tree::Entry;
use crate::port::driven::index::derived_data::{DerivedData, DerivedDataError};
use crate::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use crate::port::driven::store::object_store::{Holder, ObjectStore};
use crate::port::driving::workspaces::source_control::{FileContent, ReadFileError};
use crate::use_case::store::stored_file::chunk_downloads;

/// The file at `path` in `repository`'s `main`.
///
/// # Errors
///
/// [`ReadFileError::NotFound`] where `main` is unset or holds no file at `path`, and otherwise
/// the failure of a port.
pub async fn read_file(
    objects: &dyn ObjectStore,
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    path: &Path,
) -> Result<FileContent, ReadFileError> {
    let not_found = || ReadFileError::NotFound(path.clone());
    let main = log
        .read_ref(repository, Ref::Main)
        .await?
        .ok_or_else(not_found)?;
    let root = derived.root(repository, main).await?;
    let file = file_at(derived, repository, Some(root), path)
        .await?
        .ok_or_else(not_found)?;
    Ok(FileContent {
        kind: file.kind,
        chunked: file.chunked,
        download: objects
            .download_grant(repository, file.content, Holder::Client)
            .await?,
        chunks: chunk_downloads(objects, repository, file, Holder::Client).await?,
    })
}

/// The file at `path` in the tree rooted at `root`, if it holds one.
pub(crate) async fn file_at(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    root: Option<Address>,
    path: &Path,
) -> Result<Option<File>, DerivedDataError> {
    let Some(mut tree) = root else {
        return Ok(None);
    };
    let Some((name, directories)) = path.components().split_last() else {
        return Ok(None);
    };
    for directory in directories {
        match derived.tree(repository, tree).await?.entries.get(directory) {
            Some(Entry::Directory(subtree)) => tree = *subtree,
            Some(Entry::File(_)) | None => return Ok(None),
        }
    }
    match derived.tree(repository, tree).await?.entries.get(name) {
        Some(Entry::File(file)) => Ok(Some(*file)),
        Some(Entry::Directory(_)) | None => Ok(None),
    }
}
