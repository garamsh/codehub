//! The digest `digest-v1` of what a folder, a commit or a tag holds (ADR 0112, §Integrity
//! digests): the SHA-256 of the object's bytes and of the values of what it names, so that one
//! value stands for a version and its history without resting on SHA-1.

use std::fmt;

use sha2::{Digest, Sha256};

use crate::name::hex;
use crate::{EntryKind, Object, ObjectKind, ObjectName};

/// The digest of what a folder, a commit or a tag holds, written `digest-v1:<64 hex>`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct DigestV1([u8; 32]);

impl DigestV1 {
    /// The digest held in `bytes`, as an index row keeps it.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The digest's 32 bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for DigestV1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "digest-v1:{}", hex(&self.0))
    }
}

/// How an object names another, which decides the value the digest takes for it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum NamedKind {
    /// A file or a link: the SHA-256 of its bytes.
    File,
    /// A folder: its digest.
    Folder,
    /// A commit: its digest.
    Commit,
    /// A tag: its digest.
    Tag,
    /// A submodule, whose content is not covered: 32 zero bytes, without a lookup.
    Submodule,
}

impl NamedKind {
    fn letter(self) -> u8 {
        match self {
            Self::File => b'b',
            Self::Folder => b't',
            Self::Commit => b'c',
            Self::Tag => b'g',
            Self::Submodule => b's',
        }
    }

    fn of_target(kind: ObjectKind) -> Self {
        match kind {
            ObjectKind::File => Self::File,
            ObjectKind::Folder => Self::Folder,
            ObjectKind::Commit => Self::Commit,
            ObjectKind::Tag => Self::Tag,
        }
    }

    fn of_entry(kind: EntryKind) -> Self {
        match kind {
            EntryKind::Regular | EntryKind::Executable | EntryKind::Symlink => Self::File,
            EntryKind::Folder => Self::Folder,
            EntryKind::Submodule => Self::Submodule,
        }
    }
}

impl Object {
    /// What the object names, in the order its bytes name them: a folder each of its entries, a
    /// commit its folder and then its parents, a tag its one object, and a file nothing. A
    /// signature or a `mergetag` header names nothing here.
    #[must_use]
    pub fn named(&self) -> Vec<(NamedKind, ObjectName)> {
        match self {
            Self::File(_) => Vec::new(),
            Self::Folder(folder) => folder
                .entries()
                .iter()
                .map(|entry| (NamedKind::of_entry(entry.kind()), entry.object()))
                .collect(),
            Self::Commit(commit) => std::iter::once((NamedKind::Folder, commit.tree()))
                .chain(
                    commit
                        .parents()
                        .iter()
                        .map(|parent| (NamedKind::Commit, *parent)),
                )
                .collect(),
            Self::Tag(tag) => vec![(NamedKind::of_target(tag.target()), tag.object())],
        }
    }
}

/// The digest of `object`, or `None` for a file, which has none: the SHA-256 of its bytes stands
/// for it. `value_of` gives the value of each object it names, but a submodule: the SHA-256 of a
/// file's bytes, and the digest of a folder, a commit or a tag.
///
/// # Errors
///
/// What `value_of` returns, where it cannot give a value.
pub fn digest_v1<E>(
    object: &Object,
    mut value_of: impl FnMut(NamedKind, &ObjectName) -> Result<[u8; 32], E>,
) -> Result<Option<DigestV1>, E> {
    let kind = object.kind();
    if kind == ObjectKind::File {
        return Ok(None);
    }
    let mut hasher = Sha256::new();
    hasher.update(b"codehub digest v1\0");
    hasher.update(kind.git_word().as_bytes());
    hasher.update([0]);
    hasher.update(Sha256::digest(object.to_bytes()));
    for (named, name) in object.named() {
        let value = match named {
            NamedKind::Submodule => [0; 32],
            NamedKind::File | NamedKind::Folder | NamedKind::Commit | NamedKind::Tag => {
                value_of(named, &name)?
            }
        };
        hasher.update([named.letter()]);
        hasher.update(value);
    }
    Ok(Some(DigestV1(hasher.finalize().into())))
}
