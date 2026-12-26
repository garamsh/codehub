//! A folder: its entries, each a mode, a name and the name of an object, in the order they are
//! stored.

use std::cmp::Ordering;
use std::fmt;

use crate::{ObjectFormat, ObjectKind, ObjectName, ParseError};

/// What an entry is, as Git reads it from the type bits of its mode.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum EntryKind {
    /// A file whose mode has no owner's execute bit.
    Regular,
    /// A file whose mode has the owner's execute bit.
    Executable,
    /// A symbolic link, its target the content of its file.
    Symlink,
    /// A folder.
    Folder,
    /// A submodule: a commit of another repository. Git reads every mode whose type bits are not
    /// a file's, a link's or a folder's as one, `160000` and the odd `644` alike.
    Submodule,
}

impl EntryKind {
    /// The type of the object the entry names in this repository, or `None` for a submodule,
    /// whose commit is not in it.
    #[must_use]
    pub fn object_kind(self) -> Option<ObjectKind> {
        match self {
            Self::Regular | Self::Executable | Self::Symlink => Some(ObjectKind::File),
            Self::Folder => Some(ObjectKind::Folder),
            Self::Submodule => None,
        }
    }
}

const TYPE_BITS: u32 = 0o170_000;
const REGULAR: u32 = 0o100_000;
const SYMLINK: u32 = 0o120_000;
const FOLDER: u32 = 0o040_000;
const OWNER_EXECUTE: u32 = 0o100;

/// An entry's mode, kept as the octal digits it is stored as: Git once wrote `040000` and
/// `100664`, which it reads as `40000` and `100644`, and the digits are part of the folder's name.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Mode(Vec<u8>);

impl Mode {
    /// The mode stored as `digits`.
    ///
    /// # Errors
    ///
    /// [`EntryError::Mode`] where `digits` is empty or holds a byte that is not an octal digit.
    pub fn new(digits: &[u8]) -> Result<Self, EntryError> {
        if digits.is_empty() || !digits.iter().all(|digit| matches!(digit, b'0'..=b'7')) {
            return Err(EntryError::Mode);
        }
        Ok(Self(digits.to_vec()))
    }

    /// The mode Git writes today for an entry of `kind`.
    #[must_use]
    pub fn of(kind: EntryKind) -> Self {
        Self(
            match kind {
                EntryKind::Regular => &b"100644"[..],
                EntryKind::Executable => b"100755",
                EntryKind::Symlink => b"120000",
                EntryKind::Folder => b"40000",
                EntryKind::Submodule => b"160000",
            }
            .to_vec(),
        )
    }

    /// The octal digits as stored.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The mode's value, read as Git reads it, in an unsigned 32-bit number that wraps.
    #[must_use]
    pub fn value(&self) -> u32 {
        self.0.iter().fold(0_u32, |value, digit| {
            value.wrapping_mul(8) | u32::from(digit - b'0')
        })
    }

    /// What the entry is, as Git reads it from the mode.
    #[must_use]
    pub fn kind(&self) -> EntryKind {
        let value = self.value();
        match value & TYPE_BITS {
            REGULAR if value & OWNER_EXECUTE != 0 => EntryKind::Executable,
            REGULAR => EntryKind::Regular,
            SYMLINK => EntryKind::Symlink,
            FOLDER => EntryKind::Folder,
            _ => EntryKind::Submodule,
        }
    }
}

/// One entry of a folder.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Entry {
    mode: Mode,
    name: Vec<u8>,
    object: ObjectName,
}

impl Entry {
    /// An entry named `name` with `mode`, naming `object`. A name may be anything Git can store,
    /// `.git`, `..` and an empty name included: what a caller may record is decided elsewhere.
    ///
    /// # Errors
    ///
    /// [`EntryError::Name`] where `name` holds a NUL, which ends a name in a folder's bytes.
    pub fn new(mode: Mode, name: &[u8], object: ObjectName) -> Result<Self, EntryError> {
        if name.contains(&0) {
            return Err(EntryError::Name);
        }
        Ok(Self {
            mode,
            name: name.to_vec(),
            object,
        })
    }

    /// The entry's mode.
    #[must_use]
    pub fn mode(&self) -> &Mode {
        &self.mode
    }

    /// The entry's name.
    #[must_use]
    pub fn name(&self) -> &[u8] {
        &self.name
    }

    /// The object the entry names: a file, a folder, or for a submodule a commit of another
    /// repository.
    #[must_use]
    pub fn object(&self) -> ObjectName {
        self.object
    }

    /// What the entry is, as Git reads it from the mode.
    #[must_use]
    pub fn kind(&self) -> EntryKind {
        self.mode.kind()
    }
}

/// A folder, its entries in the order they are stored, which need not be Git's order and may
/// hold a name twice.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Folder {
    entries: Vec<Entry>,
}

impl Folder {
    /// Reads `bytes` as a folder of a repository of `format`.
    ///
    /// # Errors
    ///
    /// [`ParseError::FolderEntry`] where an entry has no octal mode followed by a space, no NUL
    /// after its name, or fewer bytes after the NUL than a name of `format`.
    pub fn parse(format: ObjectFormat, bytes: &[u8]) -> Result<Self, ParseError> {
        let mut entries = Vec::new();
        let mut rest = bytes;
        while !rest.is_empty() {
            let offset = bytes.len() - rest.len();
            let malformed = ParseError::FolderEntry { offset };
            let space = rest
                .iter()
                .position(|byte| *byte == b' ')
                .ok_or(malformed)?;
            let mode = Mode::new(rest.get(..space).unwrap_or(&[])).map_err(|_| malformed)?;
            let after_mode = rest.get(space + 1..).unwrap_or(&[]);
            let nul = after_mode
                .iter()
                .position(|byte| *byte == 0)
                .ok_or(malformed)?;
            let name = after_mode.get(..nul).unwrap_or(&[]);
            let name_end = nul + 1 + format.name_len();
            let object = after_mode
                .get(nul + 1..name_end)
                .and_then(|object| ObjectName::from_bytes(format, object).ok())
                .ok_or(malformed)?;
            entries.push(Entry {
                mode,
                name: name.to_vec(),
                object,
            });
            rest = after_mode.get(name_end..).unwrap_or(&[]);
        }
        Ok(Self { entries })
    }

    /// A folder of `entries` in the order given.
    ///
    /// # Errors
    ///
    /// [`FolderError::MixedFormats`] where the entries' objects are not all of one format.
    pub fn new(entries: Vec<Entry>) -> Result<Self, FolderError> {
        if let Some(first) = entries.first()
            && entries
                .iter()
                .any(|entry| entry.object.format() != first.object.format())
        {
            return Err(FolderError::MixedFormats);
        }
        Ok(Self { entries })
    }

    /// The entries in the order they are stored.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The folder's bytes: each entry's mode, a space, its name, a NUL and its object's name.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for entry in &self.entries {
            bytes.extend_from_slice(entry.mode.as_bytes());
            bytes.push(b' ');
            bytes.extend_from_slice(&entry.name);
            bytes.push(0);
            bytes.extend_from_slice(entry.object.as_bytes());
        }
        bytes
    }

    /// Sets `entry` in the folder, keeping the bytes of every other entry (ADR 0112). Where the
    /// folder holds the entry's name, the last entry of that name takes the new mode and object
    /// in its place, and the others of that name go. Where it does not, the entry goes before the
    /// first entry that Git's order puts after it.
    ///
    /// # Errors
    ///
    /// [`FolderError::MixedFormats`] where the entry's object is of another format than the
    /// folder's.
    pub fn set(&mut self, entry: Entry) -> Result<(), FolderError> {
        if self
            .entries
            .first()
            .is_some_and(|first| first.object.format() != entry.object.format())
        {
            return Err(FolderError::MixedFormats);
        }
        if let Some(last) = self
            .entries
            .iter()
            .rposition(|held| held.name == entry.name)
        {
            let mut kept = Vec::with_capacity(self.entries.len());
            for (index, held) in std::mem::take(&mut self.entries).into_iter().enumerate() {
                if index == last {
                    kept.push(entry.clone());
                } else if held.name != entry.name {
                    kept.push(held);
                }
            }
            self.entries = kept;
        } else {
            let at = self
                .entries
                .iter()
                .position(|held| git_order(held, &entry) == Ordering::Greater)
                .unwrap_or(self.entries.len());
            self.entries.insert(at, entry);
        }
        Ok(())
    }

    /// Removes every entry named `name`, keeping the bytes of the others, and says whether there
    /// was one.
    pub fn remove(&mut self, name: &[u8]) -> bool {
        let before = self.entries.len();
        self.entries.retain(|held| held.name != name);
        self.entries.len() != before
    }
}

/// Git's order of folder entries: by name, a folder's name read as if `/` followed it.
fn git_order(first: &Entry, second: &Entry) -> Ordering {
    let shared = first.name.len().min(second.name.len());
    let prefix = first.name.get(..shared).cmp(&second.name.get(..shared));
    if prefix != Ordering::Equal {
        return prefix;
    }
    let next = |entry: &Entry| match entry.name.get(shared) {
        Some(byte) => *byte,
        None if entry.kind() == EntryKind::Folder => b'/',
        None => 0,
    };
    next(first).cmp(&next(second))
}

/// Why an entry could not be made.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EntryError {
    /// The mode is empty or holds a byte that is not an octal digit.
    Mode,
    /// The name holds a NUL.
    Name,
}

impl fmt::Display for EntryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Mode => "a folder entry's mode is not octal digits",
            Self::Name => "a folder entry's name holds a NUL",
        })
    }
}

impl std::error::Error for EntryError {}

/// Why a folder could not be made or changed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FolderError {
    /// The entries' objects are not all of one format.
    MixedFormats,
}

impl fmt::Display for FolderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MixedFormats => f.write_str("a folder's entries are not all of one format"),
        }
    }
}

impl std::error::Error for FolderError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_kind_from_the_type_bits_as_git_does() {
        let kind = |digits: &[u8]| Mode::new(digits).unwrap().kind();
        assert_eq!(kind(b"100644"), EntryKind::Regular);
        assert_eq!(kind(b"100664"), EntryKind::Regular);
        assert_eq!(kind(b"100755"), EntryKind::Executable);
        assert_eq!(kind(b"100744"), EntryKind::Executable);
        assert_eq!(kind(b"100655"), EntryKind::Regular);
        assert_eq!(kind(b"120000"), EntryKind::Symlink);
        assert_eq!(kind(b"40000"), EntryKind::Folder);
        assert_eq!(kind(b"040000"), EntryKind::Folder);
        assert_eq!(kind(b"160000"), EntryKind::Submodule);
        assert_eq!(kind(b"644"), EntryKind::Submodule);
        assert_eq!(kind(b"60000"), EntryKind::Submodule);
        assert_eq!(kind(b"0"), EntryKind::Submodule);
        assert_eq!(Mode::new(b""), Err(EntryError::Mode));
        assert_eq!(Mode::new(b"100648"), Err(EntryError::Mode));
    }

    #[test]
    fn orders_a_folder_as_if_a_slash_followed_its_name() {
        let name = ObjectName::Sha1([0; 20]);
        let entry = |kind, entry_name: &[u8]| Entry::new(Mode::of(kind), entry_name, name).unwrap();
        // `a.b` sorts before `a/`, which a folder `a` sorts as, and after a file `a`.
        assert_eq!(
            git_order(
                &entry(EntryKind::Folder, b"a"),
                &entry(EntryKind::Regular, b"a.b")
            ),
            Ordering::Greater
        );
        assert_eq!(
            git_order(
                &entry(EntryKind::Regular, b"a"),
                &entry(EntryKind::Regular, b"a.b")
            ),
            Ordering::Less
        );
        assert_eq!(
            git_order(
                &entry(EntryKind::Folder, b"a"),
                &entry(EntryKind::Regular, b"a0")
            ),
            Ordering::Less
        );
    }
}
