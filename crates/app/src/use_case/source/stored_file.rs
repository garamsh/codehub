//! A file as the object store holds it, whole or as chunks (ADR 0082): whether it may enter a
//! tree, how long it is, and what a client downloads beside it. No chunk's bytes are read; a
//! symbolic link's target is (ADR 0107).
//!
//! A request that references objects keeps them from collection first (ADR 0083): their unclaimed
//! marks are removed, and an object whose mark a sweep has claimed is answered as missing.
//!
//! Before either, each object a change names must be one its caller may name (ADR 0113): held by
//! an accepted upload, or readable to it otherwise. Anything else is answered as missing before the
//! store or the marks are asked, so the answer is the same whether or not the object is stored. A
//! file above 8 MiB is recorded as source only once the `worker` has named it for its caller, or
//! where the caller reads it at its path.

use std::collections::BTreeSet;

use chunking::{ChunkList, WHOLE_FILE_MAX, longest_list};
use layout_rule::link::{MAX_TARGET, TargetError};

use crate::domain::source::address::Address;
use crate::domain::source::file::{File, FileKind};
use crate::domain::source::path::Path;
use crate::domain::source::upload::HeldBy;
use crate::domain::tenancy::repository::RepositoryId;
use crate::port::driven::source::collection_marks::{CollectionMarks, CollectionMarksError};
use crate::port::driven::source::content_holds::ContentHolds;
use crate::port::driven::source::object_store::{Holder, ObjectStore, ObjectStoreError};
use crate::port::driving::source::chunk_download::ChunkDownload;
use crate::port::driving::source::file_refusal::FileRefusal;

/// Why a file may not enter a tree.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Defect {
    /// The store holds no object with this address: the file's, or one of its chunks'.
    Missing(Address),
    /// The content breaks a rule.
    Refused(FileRefusal),
}

/// The store's failure for a failure of the marks, which a request meets as one of the store's.
fn unmarked(error: CollectionMarksError) -> ObjectStoreError {
    ObjectStoreError::Backend(error.to_string())
}

/// What a caller may name in a change (ADR 0113): what `held_by` holds by an accepted upload, and
/// `readable`, what it may read otherwise: for a draft, what the draft or its base holds at a path
/// the change names; for a job, what it was sent.
pub(crate) struct Nameable<'a> {
    pub(crate) holds: &'a dyn ContentHolds,
    pub(crate) held_by: HeldBy,
    pub(crate) readable: BTreeSet<Address>,
}

impl Nameable<'_> {
    /// The first of `addresses` the caller may not name, if any.
    pub(crate) async fn first_unnamed(
        &self,
        repository: RepositoryId,
        addresses: &[Address],
    ) -> Result<Option<Address>, ObjectStoreError> {
        let unread: Vec<Address> = addresses
            .iter()
            .filter(|address| !self.readable.contains(address))
            .copied()
            .collect();
        if unread.is_empty() {
            return Ok(None);
        }
        let held = self
            .holds
            .held(repository, &self.held_by, &unread)
            .await
            .map_err(|error| ObjectStoreError::Backend(error.to_string()))?;
        Ok(unread.into_iter().find(|address| !held.contains(address)))
    }

    /// The chunk list of the first of `files`, recorded as source, that the caller may not read and
    /// whose file the `worker` has not named for it (ADR 0113 "Large files"), if any.
    pub(crate) async fn first_unregistered(
        &self,
        repository: RepositoryId,
        files: impl IntoIterator<Item = File>,
    ) -> Result<Option<Address>, ObjectStoreError> {
        let lists: Vec<Address> = files
            .into_iter()
            .filter(|file| file.chunked && !self.readable.contains(&file.content))
            .map(|file| file.content)
            .collect();
        if lists.is_empty() {
            return Ok(None);
        }
        let named = self
            .holds
            .named(repository, &self.held_by, &lists)
            .await
            .map_err(|error| ObjectStoreError::Backend(error.to_string()))?;
        Ok(lists.into_iter().find(|list| !named.contains(list)))
    }
}

/// Keeps `addresses` from collection, which a request is about to reference, and returns one whose
/// mark a sweep claimed, if any: the request answers it as missing.
pub(crate) async fn keep(
    marks: &dyn CollectionMarks,
    repository: RepositoryId,
    addresses: &[Address],
) -> Result<Option<Address>, ObjectStoreError> {
    if addresses.is_empty() {
        return Ok(None);
    }
    Ok(marks
        .keep(repository, addresses)
        .await
        .map_err(unmarked)?
        .into_iter()
        .next())
}

/// The first of `files` kept out of a tree, with what keeps it out; each file at its path and of at
/// most `max_file_size` bytes, and named by a caller that may name what `nameable` says. The files'
/// objects are kept from collection first.
pub(crate) async fn first_defect<'a, I>(
    objects: &dyn ObjectStore,
    marks: &dyn CollectionMarks,
    repository: RepositoryId,
    files: I,
    max_file_size: u64,
    nameable: &Nameable<'_>,
) -> Result<Option<(File, Defect)>, ObjectStoreError>
where
    I: IntoIterator<Item = (&'a Path, File)>,
{
    let files: Vec<(&Path, File)> = files.into_iter().collect();
    let contents: Vec<Address> = files.iter().map(|(_, file)| file.content).collect();
    let missing = match nameable.first_unnamed(repository, &contents).await? {
        Some(unnamed) => Some(unnamed),
        None => keep(marks, repository, &contents).await?,
    };
    if let Some(missing) = missing {
        let file = files
            .iter()
            .map(|(_, file)| *file)
            .find(|file| file.content == missing);
        return Ok(file.map(|file| (file, Defect::Missing(missing))));
    }
    for (path, file) in files {
        if let Some(defect) = defect(
            objects,
            marks,
            repository,
            path,
            file,
            max_file_size,
            nameable,
        )
        .await?
        {
            return Ok(Some((file, defect)));
        }
    }
    Ok(None)
}

/// What keeps `file`, at `path` and of at most `max_file_size` bytes, out of a tree, if anything
/// does. Its chunks are kept from collection where the caller may name them; its own object is
/// kept by the caller.
async fn defect(
    objects: &dyn ObjectStore,
    marks: &dyn CollectionMarks,
    repository: RepositoryId,
    path: &Path,
    file: File,
    max_file_size: u64,
    nameable: &Nameable<'_>,
) -> Result<Option<Defect>, ObjectStoreError> {
    let size = match objects.size(repository, file.content).await {
        Ok(size) => size,
        Err(ObjectStoreError::NotFound(address)) => return Ok(Some(Defect::Missing(address))),
        Err(error) => return Err(error),
    };
    let refused = |refusal| Ok(Some(Defect::Refused(refusal)));
    if file.kind == FileKind::Symlink {
        return Ok(symlink_defect(objects, repository, path, file, size)
            .await?
            .map(Defect::Refused));
    }
    if !file.chunked {
        return if size > WHOLE_FILE_MAX {
            refused(FileRefusal::WholeTooLarge)
        } else if size > max_file_size {
            refused(FileRefusal::TooLarge)
        } else {
            Ok(None)
        };
    }
    // Judged before the list is read, so that an oversized object is never held in memory.
    if size > longest_list(max_file_size) {
        return refused(FileRefusal::TooLarge);
    }
    let bytes = objects.get(repository, file.content).await?;
    let list = match ChunkList::decode(&bytes) {
        Ok(list) => list,
        Err(error) => return refused(FileRefusal::InvalidList(error)),
    };
    if list.size() > max_file_size {
        return refused(FileRefusal::TooLarge);
    }
    let chunks: Vec<Address> = list
        .chunks()
        .iter()
        .map(|chunk| Address::from_digest(chunk.digest))
        .collect();
    if let Some(unnamed) = nameable.first_unnamed(repository, &chunks).await? {
        return Ok(Some(Defect::Missing(unnamed)));
    }
    if let Some(claimed) = keep(marks, repository, &chunks).await? {
        return Ok(Some(Defect::Missing(claimed)));
    }
    for chunk in list.chunks() {
        let address = Address::from_digest(chunk.digest);
        // The list's lengths are what sizes and offsets are read from, so each must be true.
        match objects.size(repository, address).await {
            Ok(size) if size == u64::from(chunk.length) => {}
            Ok(_) => return refused(FileRefusal::ChunkLengthMismatch(address)),
            Err(ObjectStoreError::NotFound(address)) => {
                return Ok(Some(Defect::Missing(address)));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

/// What keeps the symbolic link `file`, at `path`, whose object is `size` bytes long, out of a
/// tree: its target, judged by its length before its bytes are read.
async fn symlink_defect(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    path: &Path,
    file: File,
    size: u64,
) -> Result<Option<FileRefusal>, ObjectStoreError> {
    if file.chunked {
        return Ok(Some(FileRefusal::ChunkedSymlink));
    }
    if !usize::try_from(size).is_ok_and(|size| size <= MAX_TARGET) {
        return Ok(Some(FileRefusal::SymlinkTarget(TargetError::TooLong(size))));
    }
    let target = objects.get(repository, file.content).await?;
    let depth = path.components().len().saturating_sub(1);
    Ok(layout_rule::link::check(&target, depth)
        .err()
        .map(FileRefusal::SymlinkTarget))
}

/// The size in bytes of `file`: for a chunked one, what its list states.
pub(crate) async fn size(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    file: File,
) -> Result<u64, ObjectStoreError> {
    if file.chunked {
        Ok(chunk_list(objects, repository, file.content).await?.size())
    } else {
        objects.size(repository, file.content).await
    }
}

/// The objects of `file` beside the one at its content address: its chunks, in list order; none
/// for a file stored whole.
pub(crate) async fn chunk_addresses(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    file: File,
) -> Result<Vec<Address>, ObjectStoreError> {
    if !file.chunked {
        return Ok(Vec::new());
    }
    let list = chunk_list(objects, repository, file.content).await?;
    Ok(list
        .chunks()
        .iter()
        .map(|chunk| Address::from_digest(chunk.digest))
        .collect())
}

/// A grant for each chunk of `file`, in list order, for `holder` to send; none for a file stored
/// whole.
pub(crate) async fn chunk_downloads(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    file: File,
    holder: Holder,
) -> Result<Vec<ChunkDownload>, ObjectStoreError> {
    let mut downloads = Vec::new();
    for address in chunk_addresses(objects, repository, file).await? {
        downloads.push(ChunkDownload {
            address,
            download: objects.download_grant(repository, address, holder).await?,
        });
    }
    Ok(downloads)
}

/// The chunk list stored under `address`, which a tree already names.
async fn chunk_list(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    address: Address,
) -> Result<ChunkList, ObjectStoreError> {
    let bytes = objects.get(repository, address).await?;
    ChunkList::decode(&bytes)
        .map_err(|error| ObjectStoreError::Backend(format!("chunk list {address}: {error}")))
}
