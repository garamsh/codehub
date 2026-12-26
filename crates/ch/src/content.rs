//! A file's content between `ch` and the object store: one blob where it is at most 8 MiB, and
//! chunks and the list that names them above that (ADR 0082). A chunked file is held in memory one
//! chunk at a time.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use chunking::{ChunkList, WHOLE_FILE_MAX};
use layout_rule::entry::HeldBack;
use object_cache::Address;
use reqwest::Client;

use crate::api::{Api, transfer};
use crate::cache::Cache;
use crate::command::{Context, address, digest_address};
use crate::failure::Failure;
use crate::state::RepositoryRef;
use crate::wire::{FileChunk, TransferGrant, Upload};

/// What names a file's content.
#[derive(Debug)]
pub(crate) struct Identity {
    /// The content address: the file's bytes', or its chunk list's.
    pub(crate) content: String,
    /// The chunk list, where the file is stored as chunks.
    pub(crate) list: Option<ChunkList>,
}

impl Identity {
    pub(crate) fn chunked(&self) -> bool {
        self.list.is_some()
    }
}

/// What names the `length` bytes `source` holds.
fn identify(source: impl Read, length: u64) -> io::Result<Identity> {
    if length > WHOLE_FILE_MAX {
        let list = ChunkList::of(source)?;
        return Ok(Identity {
            content: address(&list.encode()),
            list: Some(list),
        });
    }
    let mut bytes = Vec::new();
    let mut source = source;
    source.read_to_end(&mut bytes)?;
    Ok(Identity {
        content: address(&bytes),
        list: None,
    })
}

/// What names the file at `path`.
pub(crate) fn identify_file(path: &Path) -> Result<Identity, Failure> {
    File::open(path)
        .and_then(|file| {
            let length = file.metadata()?.len();
            identify(file, length)
        })
        .map_err(|error| failure(path, &error))
}

/// Where uploads go.
pub(crate) struct Store<'a> {
    pub(crate) context: &'a Context,
    pub(crate) api: &'a Api<'a>,
    pub(crate) repository: &'a RepositoryRef,
}

impl Store<'_> {
    async fn put(&self, bytes: Vec<u8>) -> Result<(), Failure> {
        self.context.cache.keep(Address::of(&bytes), &bytes);
        let upload = Upload {
            address: address(&bytes),
            size: bytes.len() as u64,
        };
        let grant = self.api.request_upload(self.repository, &upload).await?;
        transfer(&self.context.http, &grant, bytes).await?;
        Ok(())
    }

    /// Uploads the file at `path`, which `identity` named, leaving out the chunks in `held`: the
    /// ones the server already keeps.
    ///
    /// # Errors
    ///
    /// Fails where the file no longer holds what `identity` named, or an upload fails.
    pub(crate) async fn upload_file(
        &self,
        path: &Path,
        identity: &Identity,
        held: BTreeSet<[u8; 32]>,
    ) -> Result<(), Failure> {
        let file = File::open(path).map_err(|error| failure(path, &error))?;
        self.upload(file, identity, held).await?.ok_or_else(|| {
            Failure::Other(format!(
                "{} changed while it was being read; run the command again",
                path.display()
            ))
        })
    }

    /// Uploads `bytes` and says what names them, leaving out the chunks in `held`.
    ///
    /// # Errors
    ///
    /// Fails where an upload fails.
    pub(crate) async fn upload_bytes(
        &self,
        bytes: &[u8],
        held: BTreeSet<[u8; 32]>,
    ) -> Result<Identity, Failure> {
        let identity = identify(bytes, bytes.len() as u64)
            .map_err(|error| Failure::Other(format!("cannot chunk the content: {error}")))?;
        self.upload(Cursor::new(bytes), &identity, held)
            .await?
            .ok_or_else(|| {
                Failure::Other("the content changed while it was uploaded".to_owned())
            })?;
        Ok(identity)
    }

    /// `None` where `source` no longer holds what `identity` named.
    async fn upload(
        &self,
        mut source: impl Read + Seek,
        identity: &Identity,
        mut held: BTreeSet<[u8; 32]>,
    ) -> Result<Option<()>, Failure> {
        let Some(list) = &identity.list else {
            let mut bytes = Vec::new();
            source.read_to_end(&mut bytes)?;
            if address(&bytes) != identity.content {
                return Ok(None);
            }
            self.put(bytes).await?;
            return Ok(Some(()));
        };
        for (offset, chunk) in list.placed() {
            if !held.insert(chunk.digest) {
                continue;
            }
            let mut bytes = vec![0; chunk.length as usize];
            source.seek(SeekFrom::Start(offset))?;
            match source.read_exact(&mut bytes) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(error) => return Err(error.into()),
            }
            if address(&bytes) != digest_address(chunk.digest) {
                return Ok(None);
            }
            self.put(bytes).await?;
        }
        // The list goes last: the server refuses one that names a chunk it lacks.
        self.put(list.encode()).await?;
        Ok(Some(()))
    }
}

/// Where a file's content can be downloaded.
#[derive(Clone, Copy)]
pub(crate) struct Remote<'a> {
    /// The grant for the object at the content address.
    pub(crate) download: &'a TransferGrant,
    /// The content address, where the server named it.
    pub(crate) content: Option<&'a str>,
    /// Whether that object is a chunk list.
    pub(crate) chunked: bool,
    /// The grants for its chunks, in list order.
    pub(crate) chunks: &'a [FileChunk],
}

/// The object at `address`: from the cache where it holds it, and else downloaded into it.
async fn object(
    http: &Client,
    cache: &Cache,
    grant: &TransferGrant,
    address: Option<&str>,
) -> Result<Vec<u8>, Failure> {
    match address.and_then(|address| cache.read(address)) {
        Some(bytes) => Ok(bytes),
        None => cache.download(http, grant, address).await,
    }
}

/// Writes the content of `remote` to `sink` and says what names it. Each chunk is checked against
/// the list before it is written.
pub(crate) async fn receive(
    http: &Client,
    cache: &Cache,
    remote: Remote<'_>,
    sink: &mut impl Write,
) -> Result<Identity, Failure> {
    let named = object(http, cache, remote.download, remote.content).await?;
    let content = address(&named);
    if !remote.chunked {
        sink.write_all(&named)?;
        return Ok(Identity {
            content,
            list: None,
        });
    }
    let list = ChunkList::decode(&named)
        .map_err(|error| Failure::Other(format!("the chunk list {content}: {error}")))?;
    let mismatch = || Failure::Other(format!("the chunks of {content} are not what it lists"));
    if list.chunks().len() != remote.chunks.len() {
        return Err(mismatch());
    }
    for (chunk, granted) in list.chunks().iter().zip(remote.chunks) {
        let expected = digest_address(chunk.digest);
        let bytes = object(http, cache, &granted.download, Some(&expected)).await?;
        sink.write_all(&bytes)?;
    }
    Ok(Identity {
        content,
        list: Some(list),
    })
}

/// Writes the content of `remote` to `target`, by way of `staging` on the same file system, so
/// that a failed download leaves `target` as it was.
///
/// # Errors
///
/// Fails where the download or the write fails, or the content is not at the address `remote`
/// names.
pub(crate) async fn receive_file(
    http: &Client,
    cache: &Cache,
    remote: Remote<'_>,
    staging: &Path,
    target: &Path,
    executable: bool,
) -> Result<Identity, Failure> {
    for path in [staging, target] {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| failure(parent, &error))?;
        }
    }
    let received = async {
        // A whole file the cache holds is copied, by reflink where the file system offers one.
        let cached = remote
            .content
            .filter(|content| !remote.chunked && cache.copy_to(content, staging));
        let identity = match cached {
            Some(content) => Identity {
                content: content.to_owned(),
                list: None,
            },
            None => {
                let mut file = File::create(staging).map_err(|error| failure(staging, &error))?;
                receive(http, cache, remote, &mut file).await?
            }
        };
        if remote
            .content
            .is_some_and(|expected| expected != identity.content)
        {
            return Err(Failure::Other(format!(
                "{} is not what the server named",
                target.display()
            )));
        }
        let mode = if executable { 0o755 } else { 0o644 };
        fs::set_permissions(staging, fs::Permissions::from_mode(mode))
            .and_then(|()| fs::rename(staging, target))
            .map_err(|error| failure(target, &error))?;
        Ok(identity)
    }
    .await;
    if received.is_err() {
        // The failure to report is the one that ended the download.
        let _ = fs::remove_file(staging);
    }
    received
}

/// Lays out the symbolic link of `remote` at `target`, the view's `path`, by way of `staging`, and
/// says what names it, or why the layout rules held it back (ADR 0112). The link's target is the
/// object `remote` names, which the cache may hold.
///
/// # Errors
///
/// Fails where the download fails, the object is not at the address `remote` names, or the link
/// cannot be made.
pub(crate) async fn receive_link(
    http: &Client,
    cache: &Cache,
    remote: Remote<'_>,
    staging: &Path,
    target: &Path,
    path: &str,
) -> Result<Result<Identity, HeldBack>, Failure> {
    if remote.chunked {
        return Err(Failure::Other(format!(
            "{path} is named a chunked symbolic link, which the format does not hold"
        )));
    }
    let bytes = object(http, cache, remote.download, remote.content).await?;
    let content = address(&bytes);
    if remote.content.is_some_and(|expected| expected != content) {
        return Err(Failure::Other(format!(
            "{} is not what the server named",
            target.display()
        )));
    }
    if let Some(why) = crate::view::link(target, path, &bytes, staging)? {
        return Ok(Err(why));
    }
    Ok(Ok(Identity {
        content,
        list: None,
    }))
}

fn failure(path: &Path, error: &io::Error) -> Failure {
    Failure::Other(format!("{}: {error}", path.display()))
}
