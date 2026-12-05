//! Files above [`WHOLE_FILE_MAX`] as chunks (ADR 0082): where the boundaries fall, and the
//! chunk-list object that names the chunks. The server, `ch` and the runner share it, since a
//! content has one form only where all three agree.

use std::fmt;
use std::io::{self, Read};

use fastcdc::v2020::{Error, Normalization, StreamCDC};
use sha2::{Digest, Sha256};

/// The largest file stored as one blob, in bytes; a larger one is stored only as chunks.
pub const WHOLE_FILE_MAX: u64 = 8 * 1024 * 1024;
/// The smallest chunk, in bytes, but for a list's last.
pub const MIN_CHUNK: u32 = 512 * 1024;
/// The average chunk the boundaries aim at, in bytes.
pub const AVERAGE_CHUNK: u32 = 2 * 1024 * 1024;
/// The largest chunk, in bytes.
pub const MAX_CHUNK: u32 = 8 * 1024 * 1024;

const FORMAT_VERSION: u8 = 0x01;
const CHUNK_LIST_KIND: u8 = 0x04;
const SHA256: u8 = 0x01;
const DIGEST_LENGTH: u32 = 32;
/// Header, size and count.
const LIST_PREFIX: u64 = 2 + 8 + 4;
/// A chunk's length, the algorithm byte, the digest's length and the digest.
const ENTRY: u64 = 4 + 1 + 4 + 32;

/// One chunk of a file: a blob, named by the SHA-256 of its bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Chunk {
    /// The chunk's size in bytes.
    pub length: u32,
    /// The SHA-256 of the chunk's bytes.
    pub digest: [u8; 32],
}

/// The chunks of one file, in file order. A value of this type obeys every rule of the format.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ChunkList {
    size: u64,
    chunks: Vec<Chunk>,
}

/// Why chunks, or bytes, are not a chunk list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ListError {
    /// The bytes are not the encoding of a chunk list.
    Malformed,
    /// The lengths do not add up to the size the list states.
    SizeMismatch,
    /// The size is not above [`WHOLE_FILE_MAX`].
    NotLarge,
    /// A chunk is above [`MAX_CHUNK`].
    ChunkTooLarge,
    /// A chunk before the last is below [`MIN_CHUNK`].
    ChunkTooSmall,
    /// The chunks do not fit the `u32` that counts them.
    TooMany,
}

impl fmt::Display for ListError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Malformed => "not the encoding of a chunk list",
            Self::SizeMismatch => "the chunk lengths do not add up to the file's size",
            Self::NotLarge => "a file of at most 8 MiB is stored whole",
            Self::ChunkTooLarge => "a chunk is above 8 MiB",
            Self::ChunkTooSmall => "a chunk before the last is below 512 KiB",
            Self::TooMany => "too many chunks",
        })
    }
}

impl std::error::Error for ListError {}

/// The length of the longest chunk list a file of at most `max_file_size` bytes has, so that a
/// reader can refuse a longer object before reading it.
#[must_use]
pub fn longest_list(max_file_size: u64) -> u64 {
    let chunks = (max_file_size / u64::from(MIN_CHUNK)).saturating_add(1);
    chunks.saturating_mul(ENTRY).saturating_add(LIST_PREFIX)
}

impl ChunkList {
    /// The list of `chunks`.
    ///
    /// # Errors
    ///
    /// [`ListError`] where the chunks break a rule of the format.
    pub fn new(chunks: Vec<Chunk>) -> Result<Self, ListError> {
        if u32::try_from(chunks.len()).is_err() {
            return Err(ListError::TooMany);
        }
        if chunks.iter().any(|chunk| chunk.length > MAX_CHUNK) {
            return Err(ListError::ChunkTooLarge);
        }
        let but_last = chunks.split_last().map_or(&[][..], |(_, rest)| rest);
        if but_last.iter().any(|chunk| chunk.length < MIN_CHUNK) {
            return Err(ListError::ChunkTooSmall);
        }
        let size = chunks.iter().map(|chunk| u64::from(chunk.length)).sum();
        if size <= WHOLE_FILE_MAX {
            return Err(ListError::NotLarge);
        }
        Ok(Self { size, chunks })
    }

    /// Cuts `source`, which holds more than [`WHOLE_FILE_MAX`] bytes, with FastCDC. Holds one
    /// chunk in memory at a time.
    ///
    /// # Errors
    ///
    /// The failure to read `source`, or an [`io::ErrorKind::InvalidData`] error where what it
    /// held is not large enough to be chunked.
    pub fn of(source: impl Read) -> io::Result<Self> {
        let mut chunks = Vec::new();
        for cut in StreamCDC::with_level(
            source,
            MIN_CHUNK as usize,
            AVERAGE_CHUNK as usize,
            MAX_CHUNK as usize,
            Normalization::Level1,
        ) {
            let cut = cut.map_err(|error: Error| io::Error::from(error))?;
            chunks.push(Chunk {
                length: u32::try_from(cut.length).map_err(io::Error::other)?,
                digest: Sha256::digest(&cut.data).into(),
            });
        }
        Self::new(chunks).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    /// The file's size in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The chunks, in file order.
    #[must_use]
    pub fn chunks(&self) -> &[Chunk] {
        &self.chunks
    }

    /// Each chunk with the offset in the file it starts at.
    pub fn placed(&self) -> impl Iterator<Item = (u64, Chunk)> + '_ {
        self.chunks.iter().scan(0_u64, |at, chunk| {
            let offset = *at;
            *at += u64::from(chunk.length);
            Some((offset, *chunk))
        })
    }

    /// The chunk-list object: object kind `0x04` of format version 1. Its SHA-256 is the file's
    /// content address.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = vec![FORMAT_VERSION, CHUNK_LIST_KIND];
        bytes.extend_from_slice(&self.size.to_be_bytes());
        // `new` refused a count above `u32::MAX`.
        let count = u32::try_from(self.chunks.len()).unwrap_or(u32::MAX);
        bytes.extend_from_slice(&count.to_be_bytes());
        for chunk in &self.chunks {
            bytes.extend_from_slice(&chunk.length.to_be_bytes());
            bytes.push(SHA256);
            bytes.extend_from_slice(&DIGEST_LENGTH.to_be_bytes());
            bytes.extend_from_slice(&chunk.digest);
        }
        bytes
    }

    /// Reads a chunk-list object.
    ///
    /// # Errors
    ///
    /// [`ListError`] where the bytes are not a chunk list that obeys the rules of the format.
    pub fn decode(bytes: &[u8]) -> Result<Self, ListError> {
        let mut rest = bytes;
        if take::<2>(&mut rest)? != [FORMAT_VERSION, CHUNK_LIST_KIND] {
            return Err(ListError::Malformed);
        }
        let size = u64::from_be_bytes(take(&mut rest)?);
        let count = u32::from_be_bytes(take(&mut rest)?);
        let mut chunks = Vec::new();
        for _ in 0..count {
            let length = u32::from_be_bytes(take(&mut rest)?);
            if take::<1>(&mut rest)? != [SHA256]
                || u32::from_be_bytes(take(&mut rest)?) != DIGEST_LENGTH
            {
                return Err(ListError::Malformed);
            }
            chunks.push(Chunk {
                length,
                digest: take(&mut rest)?,
            });
        }
        if !rest.is_empty() {
            return Err(ListError::Malformed);
        }
        let list = Self::new(chunks)?;
        if list.size == size {
            Ok(list)
        } else {
            Err(ListError::SizeMismatch)
        }
    }
}

fn take<const N: usize>(rest: &mut &[u8]) -> Result<[u8; N], ListError> {
    let (head, tail) = rest.split_first_chunk::<N>().ok_or(ListError::Malformed)?;
    *rest = tail;
    Ok(*head)
}
