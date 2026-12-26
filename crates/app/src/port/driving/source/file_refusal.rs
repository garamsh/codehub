//! Why the server refuses a file's content in a change, a write-back or an output tree (ADR 0082,
//! ADR 0107).

use std::fmt;

pub use chunking::ListError;
pub use layout_rule::link::TargetError;

use crate::domain::source::address::Address;

/// The largest file taken where the deployment sets no other bound, in bytes: 64 GiB.
pub const DEFAULT_MAX_FILE_SIZE: u64 = 64 * 1024 * 1024 * 1024;

/// What a file's stored content breaks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileRefusal {
    /// A file stored as one blob is above the largest such a file may be.
    WholeTooLarge,
    /// The file is above the largest the server takes.
    TooLarge,
    /// A chunked file's object is not a chunk list.
    InvalidList(ListError),
    /// The chunk stored under this address is not of the length the list states for it.
    ChunkLengthMismatch(Address),
    /// A symbolic link is named as chunked; its target is always stored whole.
    ChunkedSymlink,
    /// A symbolic link's target breaks the rule a target keeps.
    SymlinkTarget(TargetError),
}

impl fmt::Display for FileRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WholeTooLarge => f.write_str("a file above 8 MiB is stored only as chunks"),
            Self::TooLarge => f.write_str("the file is above the largest this server takes"),
            Self::InvalidList(error) => write!(f, "{error}"),
            Self::ChunkLengthMismatch(chunk) => {
                write!(f, "chunk {chunk} is not of the length its list states")
            }
            Self::ChunkedSymlink => f.write_str("a symbolic link's target is stored whole"),
            Self::SymlinkTarget(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for FileRefusal {}
