//! A file as the object store holds it, whole or as chunks (ADR 0082): whether it may enter a
//! tree, how long it is, and what a client downloads beside it. No chunk's bytes are read; a
//! symbolic link's target is (ADR 0107).

use chunking::{ChunkList, WHOLE_FILE_MAX, longest_list};
use link_target::{MAX_TARGET, TargetError};

use crate::domain::source::address::Address;
use crate::domain::source::file::{File, FileKind};
use crate::domain::source::path::Path;
use crate::domain::tenancy::repository::RepositoryId;
use crate::port::driven::source::object_store::{ObjectStore, ObjectStoreError};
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

/// What keeps `file`, at `path` and of at most `max_file_size` bytes, out of a tree, if anything
/// does.
pub(crate) async fn defect(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    path: &Path,
    file: File,
    max_file_size: u64,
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
    Ok(link_target::check(&target, depth)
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

/// A grant for each chunk of `file`, in list order; none for a file stored whole.
pub(crate) async fn chunk_downloads(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    file: File,
) -> Result<Vec<ChunkDownload>, ObjectStoreError> {
    let mut downloads = Vec::new();
    for address in chunk_addresses(objects, repository, file).await? {
        downloads.push(ChunkDownload {
            address,
            download: objects.download_grant(repository, address).await?,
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
