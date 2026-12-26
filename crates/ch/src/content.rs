//! A file's content between `ch` and the object store: one blob where it is at most 8 MiB, and
//! chunks and the list that names them above that (ADR 0082), which the server names once it has
//! read them (ADR 0126). A chunked file is held in memory one chunk at a time.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use chunking::{ChunkList, WHOLE_FILE_MAX};
use layout_rule::entry::HeldBack;
use object_cache::Address;
use reqwest::Client;

use crate::api::{Api, transfer};
use crate::cache::Cache;
use crate::command::{Context, address, digest_address};
use crate::failure::Failure;
use crate::state::RepositoryRef;
use crate::wire::{
    DraftAcceptance, DraftFileRegistration, DraftUploads, FileChunk, RegisteredState,
    TransferGrant, Upload, UploadGrant,
};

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

/// How many uploads one acceptance names at most, as the server takes.
const ACCEPT_LIMIT: usize = 1000;

/// How many bytes one batch sends at most: its grants last 15 minutes, which a slow link sends
/// this much in, where the 256 MiB the server takes would outlast them.
const BATCH_BYTES: u64 = 64 << 20;

/// Where an object's bytes are read from when it is sent.
enum Source {
    /// Bytes held in memory.
    Bytes(Vec<u8>),
    /// `length` bytes of the file at `path`, from `offset`.
    File {
        path: PathBuf,
        offset: u64,
        length: u64,
    },
}

/// An object to send, by its address.
struct Pending {
    address: String,
    size: u64,
    source: Source,
}

impl Pending {
    /// The object's bytes.
    ///
    /// # Errors
    ///
    /// Fails where the file no longer holds them.
    fn read(&self) -> Result<Vec<u8>, Failure> {
        let bytes = match &self.source {
            Source::Bytes(bytes) => bytes.clone(),
            Source::File {
                path,
                offset,
                length,
            } => {
                let changed = || {
                    Failure::Other(format!(
                        "{} changed while it was being read; run the command again",
                        path.display()
                    ))
                };
                let mut file = File::open(path).map_err(|error| failure(path, &error))?;
                file.seek(SeekFrom::Start(*offset))?;
                let mut bytes = vec![0; usize::try_from(*length).map_err(|_| changed())?];
                match file.read_exact(&mut bytes) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                        return Err(changed());
                    }
                    Err(error) => return Err(error.into()),
                }
                if address(&bytes) != self.address {
                    return Err(changed());
                }
                bytes
            }
        };
        Ok(bytes)
    }
}

/// How many times a large file is registered, its missing chunks uploaded between, before `ch`
/// gives up.
const REGISTER_TRIES: u32 = 4;

/// How long the server holds each read of a registration that is pending, in seconds.
const REGISTERED_WAIT: u64 = 30;

/// How many times a pending registration is read before `ch` gives up: half an hour.
const REGISTERED_READS: u32 = 60;

/// Where uploads go: the objects of the files added are sent by [`Store::send`], for the draft
/// `draft`. An object of a file of at most 8 MiB is accepted before it is recorded; a larger file
/// is registered, its chunks uploaded where the server misses them, until the server has named it
/// (ADR 0113, ADR 0126).
pub(crate) struct Store<'a> {
    pub(crate) context: &'a Context,
    pub(crate) api: &'a Api<'a>,
    pub(crate) repository: &'a RepositoryRef,
    pub(crate) draft: &'a str,
    pending: Vec<Pending>,
    /// The chunks of the large files added, by address.
    chunks: BTreeMap<String, Pending>,
    /// The large files added: the path each is to be recorded at, and its chunks.
    large: Vec<(String, ChunkList)>,
}

impl<'a> Store<'a> {
    pub(crate) const fn new(
        context: &'a Context,
        api: &'a Api<'a>,
        repository: &'a RepositoryRef,
        draft: &'a str,
    ) -> Self {
        Self {
            context,
            api,
            repository,
            draft,
            pending: Vec::new(),
            chunks: BTreeMap::new(),
            large: Vec::new(),
        }
    }

    /// Adds the file at `path`, which `identity` named, to be recorded at `at`. Its bytes are read
    /// again when they are sent, and checked against `identity`.
    ///
    /// # Errors
    ///
    /// Fails where the file cannot be read.
    pub(crate) fn add_file(
        &mut self,
        at: &str,
        path: &Path,
        identity: &Identity,
    ) -> Result<(), Failure> {
        let Some(list) = &identity.list else {
            let length = fs::metadata(path)
                .map_err(|error| failure(path, &error))?
                .len();
            self.pending.push(Pending {
                address: identity.content.clone(),
                size: length,
                source: Source::File {
                    path: path.to_owned(),
                    offset: 0,
                    length,
                },
            });
            return Ok(());
        };
        for (offset, chunk) in list.placed() {
            self.chunks
                .entry(digest_address(chunk.digest))
                .or_insert_with(|| Pending {
                    address: digest_address(chunk.digest),
                    size: u64::from(chunk.length),
                    source: Source::File {
                        path: path.to_owned(),
                        offset,
                        length: u64::from(chunk.length),
                    },
                });
        }
        self.large.push((at.to_owned(), list.clone()));
        Ok(())
    }

    /// Adds `bytes`, to be recorded at `at`, and says what names them.
    ///
    /// # Errors
    ///
    /// Fails where the bytes cannot be chunked.
    pub(crate) fn add_bytes(&mut self, at: &str, bytes: &[u8]) -> Result<Identity, Failure> {
        let identity = identify(bytes, bytes.len() as u64)
            .map_err(|error| Failure::Other(format!("cannot chunk the content: {error}")))?;
        let Some(list) = &identity.list else {
            self.pending.push(Pending {
                address: identity.content.clone(),
                size: bytes.len() as u64,
                source: Source::Bytes(bytes.to_vec()),
            });
            return Ok(identity);
        };
        for (offset, chunk) in list.placed() {
            let start = usize::try_from(offset).ok();
            let end = start.and_then(|start| start.checked_add(chunk.length as usize));
            let Some(part) = start
                .zip(end)
                .and_then(|(start, end)| bytes.get(start..end))
            else {
                return Err(Failure::Other(
                    "the content changed while it was uploaded".to_owned(),
                ));
            };
            self.chunks
                .entry(digest_address(chunk.digest))
                .or_insert_with(|| Pending {
                    address: digest_address(chunk.digest),
                    size: u64::from(chunk.length),
                    source: Source::Bytes(part.to_vec()),
                });
        }
        self.large.push((at.to_owned(), list.clone()));
        Ok(identity)
    }

    /// Sends what was added: asks for grants, uploads under them and has the server accept the
    /// uploads, a batch at a time ([`batches`]), so that a snapshot of many files makes few
    /// acceptances; then registers each large file until the server has named it. Each object
    /// sent is kept in the cache.
    ///
    /// # Errors
    ///
    /// Fails where a file no longer holds what was added, a call or an upload fails, the server
    /// does not accept an upload, or it refuses or does not name a large file.
    pub(crate) async fn send(&mut self) -> Result<(), Failure> {
        let pending = std::mem::take(&mut self.pending);
        for batch in batches(pending.iter().collect()) {
            self.send_batch(&batch).await?;
        }
        for (at, list) in std::mem::take(&mut self.large) {
            self.register(&at, &list).await?;
        }
        Ok(())
    }

    /// Registers the large file `list` to be recorded at `at`, uploading and having the server
    /// accept the chunks it answers missing, and waits until the server names it.
    async fn register(&self, at: &str, list: &ChunkList) -> Result<(), Failure> {
        let registration = DraftFileRegistration {
            draft: self.draft.to_owned(),
            path: at.to_owned(),
            size: list.size(),
            chunks: list
                .chunks()
                .iter()
                .map(|chunk| Upload {
                    address: digest_address(chunk.digest),
                    size: u64::from(chunk.length),
                })
                .collect(),
        };
        for _ in 0..REGISTER_TRIES {
            let mut answer = self
                .api
                .register_file(self.repository, &registration)
                .await?;
            let mut reads = 0;
            while answer.state == RegisteredState::Pending && reads < REGISTERED_READS {
                answer = self
                    .api
                    .registered_file(self.repository, &answer.id, REGISTERED_WAIT)
                    .await?;
                reads += 1;
            }
            match answer.state {
                RegisteredState::Accepted => return Ok(()),
                RegisteredState::Refused => {
                    return Err(Failure::Other(format!(
                        "the server refused {at}: {}",
                        answer.reason.unwrap_or_default()
                    )));
                }
                RegisteredState::Pending => break,
                RegisteredState::Missing => {
                    let missing = answer
                        .missing
                        .iter()
                        .map(|address| {
                            self.chunks.get(address).ok_or_else(|| {
                                Failure::Other(format!(
                                    "the server misses {address}, which is no chunk of {at}"
                                ))
                            })
                        })
                        .collect::<Result<Vec<&Pending>, Failure>>()?;
                    // Each batch is accepted as soon as it is uploaded, so that a file whose
                    // chunks take longer to upload than a grant stands is resumed from what was
                    // held (ADR 0126).
                    for batch in batches(missing) {
                        self.send_batch(&batch).await?;
                    }
                }
            }
        }
        Err(Failure::Other(format!(
            "the server has not named {at} yet; run the command again"
        )))
    }

    /// Asks for grants for `batch`, uploads what is granted, and has the server accept it.
    async fn send_batch(&self, batch: &[&Pending]) -> Result<(), Failure> {
        if batch.is_empty() {
            return Ok(());
        }
        let request = DraftUploads {
            draft: self.draft.to_owned(),
            contents: batch
                .iter()
                .map(|object| Upload {
                    address: object.address.clone(),
                    size: object.size,
                })
                .collect(),
        };
        let answer = self.api.request_uploads(self.repository, &request).await?;
        let mut grants: BTreeMap<String, UploadGrant> = answer
            .grants
            .into_iter()
            .map(|grant| (grant.address.clone(), grant))
            .collect();
        let mut uploads = Vec::new();
        for object in batch {
            let bytes = object.read()?;
            self.context.cache.keep(Address::of(&bytes), &bytes);
            if let Some(grant) = grants.remove(&object.address) {
                transfer(&self.context.http, &grant.grant, bytes).await?;
                uploads.push((grant.upload, grant.address));
            }
        }
        if uploads.is_empty() {
            return Ok(());
        }
        let acceptance = DraftAcceptance {
            draft: self.draft.to_owned(),
            uploads: uploads.iter().map(|(upload, _)| upload.clone()).collect(),
        };
        let accepted = self
            .api
            .accept_uploads(self.repository, &acceptance)
            .await?;
        let accepted: BTreeSet<String> = accepted.accepted.into_iter().collect();
        match uploads
            .into_iter()
            .find(|(upload, _)| !accepted.contains(upload))
        {
            Some((_, address)) => Err(Failure::Other(format!(
                "the server did not accept the upload of {address}; run the command again"
            ))),
            None => Ok(()),
        }
    }
}

/// `pending` once each by address, in batches of at most [`ACCEPT_LIMIT`] objects and
/// [`BATCH_BYTES`]; an object larger than that is a batch of its own.
fn batches(pending: Vec<&Pending>) -> Vec<Vec<&Pending>> {
    let mut seen = BTreeSet::new();
    let mut batches: Vec<Vec<&Pending>> = Vec::new();
    let mut bytes = 0_u64;
    for object in pending {
        if !seen.insert(object.address.clone()) {
            continue;
        }
        match batches.last_mut() {
            Some(batch)
                if batch.len() < ACCEPT_LIMIT
                    && bytes.saturating_add(object.size) <= BATCH_BYTES =>
            {
                bytes = bytes.saturating_add(object.size);
                batch.push(object);
            }
            Some(_) | None => {
                bytes = object.size;
                batches.push(vec![object]);
            }
        }
    }
    batches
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

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(name: &str, size: u64) -> Pending {
        Pending {
            address: name.to_owned(),
            size,
            source: Source::Bytes(Vec::new()),
        }
    }

    fn sizes(batches: &[Vec<&Pending>]) -> Vec<Vec<u64>> {
        batches
            .iter()
            .map(|batch| batch.iter().map(|object| object.size).collect())
            .collect()
    }

    #[test]
    fn a_batch_holds_at_most_64_mib_once_each() {
        let mib = 1 << 20;
        let objects = [
            pending("a", 40 * mib),
            pending("b", 20 * mib),
            pending("a", 40 * mib),
            pending("c", 10 * mib),
            pending("d", 100 * mib),
            pending("e", mib),
        ];
        assert_eq!(
            sizes(&batches(objects.iter().collect())),
            [
                vec![40 * mib, 20 * mib],
                vec![10 * mib],
                vec![100 * mib],
                vec![mib]
            ]
        );
    }

    #[test]
    fn a_batch_names_at_most_a_thousand_objects() {
        let objects: Vec<Pending> = (0..1001)
            .map(|index| pending(&index.to_string(), 1))
            .collect();
        let lengths: Vec<usize> = batches(objects.iter().collect())
            .iter()
            .map(Vec::len)
            .collect();
        assert_eq!(lengths, [1000, 1]);
    }
}
