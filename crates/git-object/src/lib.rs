//! Git objects, read and written byte for byte (ADR 0112): their names in a repository's format,
//! `git-sha1` or `git-sha256`, files, folders, commits and annotated tags, and the digest
//! `digest-v1` of what a folder, a commit or a tag holds.
//!
//! Git calls a file a blob and a folder a tree; this crate uses codehub's words and writes Git's
//! in the bytes. It performs no I/O and starts no `git` process. Reading keeps every object that
//! Git's own parser takes, odd modes, names and headers included, and writing an object read gives
//! back its bytes, so its name is unchanged. What a caller may record is narrower, and
//! [`check_record`] and [`check_folder`] hold its rules.

mod commit;
mod digest;
mod folder;
mod gitmodules;
mod header;
mod name;
mod record;
mod tag;

use std::borrow::Cow;
use std::fmt;

pub use commit::Commit;
pub use digest::{DigestV1, NamedKind, digest_v1};
pub use folder::{Entry, EntryError, EntryKind, Folder, FolderError, Mode};
pub use header::{BuildError, Header, Headers};
pub use name::{CollisionDetected, NameError, ObjectFormat, ObjectName, name_object};
pub use record::{
    MAX_ATTRIBUTES_LINE, MAX_FOLDER, MAX_GIT_FILE, MAX_NAME, MAX_PATH, RecordError, check_folder,
    check_record,
};
pub use tag::Tag;

/// The type of an object, as its Git header names it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ObjectKind {
    /// A file's or a link's content: Git's `blob`.
    File,
    /// A folder: Git's `tree`.
    Folder,
    /// A commit.
    Commit,
    /// An annotated tag.
    Tag,
}

impl ObjectKind {
    /// The word Git writes for the type in an object's header and in a tag's `type` line.
    #[must_use]
    pub fn git_word(self) -> &'static str {
        match self {
            Self::File => "blob",
            Self::Folder => "tree",
            Self::Commit => "commit",
            Self::Tag => "tag",
        }
    }

    /// The type Git's `word` names, if it names one.
    #[must_use]
    pub fn from_git_word(word: &[u8]) -> Option<Self> {
        match word {
            b"blob" => Some(Self::File),
            b"tree" => Some(Self::Folder),
            b"commit" => Some(Self::Commit),
            b"tag" => Some(Self::Tag),
            _ => None,
        }
    }
}

/// An object of any type.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Object {
    /// A file's or a link's content, which any bytes are.
    File(Vec<u8>),
    /// A folder.
    Folder(Folder),
    /// A commit.
    Commit(Commit),
    /// An annotated tag.
    Tag(Tag),
}

impl Object {
    /// Reads `bytes` as an object of `kind` in a repository of `format`.
    ///
    /// # Errors
    ///
    /// [`ParseError`] where Git's parser would not take the bytes as that type.
    pub fn parse(
        format: ObjectFormat,
        kind: ObjectKind,
        bytes: Vec<u8>,
    ) -> Result<Self, ParseError> {
        Ok(match kind {
            ObjectKind::File => Self::File(bytes),
            ObjectKind::Folder => Self::Folder(Folder::parse(format, &bytes)?),
            ObjectKind::Commit => Self::Commit(Commit::parse(format, bytes)?),
            ObjectKind::Tag => Self::Tag(Tag::parse(format, bytes)?),
        })
    }

    /// The object's type.
    #[must_use]
    pub fn kind(&self) -> ObjectKind {
        match self {
            Self::File(_) => ObjectKind::File,
            Self::Folder(_) => ObjectKind::Folder,
            Self::Commit(_) => ObjectKind::Commit,
            Self::Tag(_) => ObjectKind::Tag,
        }
    }

    /// The object's bytes, without the Git header.
    #[must_use]
    pub fn to_bytes(&self) -> Cow<'_, [u8]> {
        match self {
            Self::File(bytes) => Cow::Borrowed(bytes),
            Self::Folder(folder) => Cow::Owned(folder.to_bytes()),
            Self::Commit(commit) => Cow::Borrowed(commit.as_bytes()),
            Self::Tag(tag) => Cow::Borrowed(tag.as_bytes()),
        }
    }

    /// The object's name in a repository of `format`.
    ///
    /// # Errors
    ///
    /// [`CollisionDetected`] where `format` is SHA-1 and the bytes show a known collision attack.
    pub fn name(&self, format: ObjectFormat) -> Result<ObjectName, CollisionDetected> {
        name_object(format, self.kind(), &self.to_bytes())
    }
}

/// Why bytes are not an object of the type they were read as. Each case is one Git's own parser
/// refuses too.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ParseError {
    /// The folder entry at this byte offset has no octal mode followed by a space, no NUL after
    /// its name, or fewer bytes after the NUL than a name of the repository's format.
    FolderEntry {
        /// Where the entry starts in the folder's bytes.
        offset: usize,
    },
    /// The commit does not start with `tree`, a name in hexadecimal and a newline.
    CommitTree,
    /// A `parent` line after the tree does not hold a name in hexadecimal and a newline.
    CommitParent {
        /// The parent's place, from 0.
        index: usize,
    },
    /// The tag does not start with `object`, a name in hexadecimal and a newline.
    TagObject,
    /// The tag's second line is not `type` and the word of a type.
    TagType,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FolderEntry { offset } => {
                write!(f, "the folder entry at byte {offset} is malformed")
            }
            Self::CommitTree => f.write_str("a commit does not start with its tree's name"),
            Self::CommitParent { index } => write!(f, "a commit's parent {index} is malformed"),
            Self::TagObject => f.write_str("a tag does not start with its object's name"),
            Self::TagType => f.write_str("a tag's type line is missing or names no type"),
        }
    }
}

impl std::error::Error for ParseError {}

/// Reads `prefix`, a name of `format` in hexadecimal and a newline at the start of `bytes`, and
/// returns the name and what follows the newline.
fn named_line<'a>(
    bytes: &'a [u8],
    prefix: &[u8],
    format: ObjectFormat,
) -> Option<(ObjectName, &'a [u8])> {
    let rest = bytes.strip_prefix(prefix)?;
    let hex_len = format.name_len() * 2;
    let hex = rest.get(..hex_len)?;
    let rest = rest.get(hex_len..)?.strip_prefix(b"\n")?;
    let name = ObjectName::from_hex(format, hex).ok()?;
    Some((name, rest))
}
