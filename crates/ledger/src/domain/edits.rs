//! The digest of what a version changes against its first parent (ADR 0115, "The digest of the
//! edits").

use std::collections::BTreeMap;

use super::digest::{CommitName, EditsDigest, sha256};

/// An entry's mode, kept as the octal digits the folder stores it as: Git once wrote `100664`
/// for a file and reads the odd `644` as a submodule, and the digits are part of the folder's
/// name (ADR 0112), so they are part of the edits too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mode(Vec<u8>);

impl Mode {
    const FILE: &'static [u8] = b"100644";
    const EXECUTABLE: &'static [u8] = b"100755";
    const LINK: &'static [u8] = b"120000";
    const SUBMODULE: &'static [u8] = b"160000";

    /// The mode stored as `digits`, none where they are empty or not all octal digits.
    #[must_use]
    pub fn new(digits: &[u8]) -> Option<Self> {
        (!digits.is_empty() && digits.iter().all(|digit| matches!(digit, b'0'..=b'7')))
            .then(|| Self(digits.to_vec()))
    }

    /// The octal digits as stored.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// What a folder holds at a path: a file, a link or a submodule, by its mode as the folder stores
/// it and 32 bytes that stand for its content. A folder is not an entry here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    mode: Mode,
    sha256: [u8; 32],
}

impl Entry {
    /// A file or a link stored under `mode`, by its bytes or its target's.
    #[must_use]
    pub fn stored(mode: Mode, bytes: &[u8]) -> Self {
        Self {
            mode,
            sha256: sha256(&[bytes]),
        }
    }

    /// A submodule stored under `mode`, by the name it is pinned by, written with its format.
    #[must_use]
    pub fn stored_submodule(mode: Mode, name: &CommitName) -> Self {
        Self {
            mode,
            sha256: sha256(&[name.to_string().as_bytes()]),
        }
    }

    /// A file of `bytes` as Git writes it today, `100755` where it is executable, else `100644`.
    #[must_use]
    pub fn file(executable: bool, bytes: &[u8]) -> Self {
        let mode = if executable {
            Mode::EXECUTABLE
        } else {
            Mode::FILE
        };
        Self::stored(Mode(mode.to_vec()), bytes)
    }

    /// [`Entry::file`] of bytes whose SHA-256 is `sha256`.
    #[must_use]
    pub fn file_of(executable: bool, sha256: [u8; 32]) -> Self {
        Self {
            sha256,
            ..Self::file(executable, b"")
        }
    }

    /// [`Entry::link`] to a target whose SHA-256 is `sha256`.
    #[must_use]
    pub fn link_of(sha256: [u8; 32]) -> Self {
        Self {
            sha256,
            ..Self::link(b"")
        }
    }

    /// A link whose target is `target`, `120000`.
    #[must_use]
    pub fn link(target: &[u8]) -> Self {
        Self::stored(Mode(Mode::LINK.to_vec()), target)
    }

    /// A submodule pinned by `name`, `160000`.
    #[must_use]
    pub fn submodule(name: &CommitName) -> Self {
        Self::stored_submodule(Mode(Mode::SUBMODULE.to_vec()), name)
    }

    /// The mode, a zero byte, and the 32 bytes that stand for the content.
    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.mode.as_bytes());
        out.push(0);
        out.extend_from_slice(&self.sha256);
    }
}

/// A path a version changes, with its entry before and after; none where it is not there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedPath {
    /// The path's bytes.
    pub path: Vec<u8>,
    /// The entry before, none where the path was not there.
    pub before: Option<Entry>,
    /// The entry after, none where the path is deleted.
    pub after: Option<Entry>,
}

impl EditsDigest {
    /// The digest of `changed`, in the order of the paths' bytes; of two equal paths the last
    /// counts. None where nothing changes.
    #[must_use]
    pub fn of(changed: impl IntoIterator<Item = ChangedPath>) -> Option<Self> {
        let paths: BTreeMap<Vec<u8>, (Option<Entry>, Option<Entry>)> = changed
            .into_iter()
            .map(|changed| (changed.path, (changed.before, changed.after)))
            .collect();
        if paths.is_empty() {
            return None;
        }
        let mut bytes = b"codehub edits v1\0".to_vec();
        for (path, (before, after)) in paths {
            bytes.extend_from_slice(&path);
            bytes.push(0);
            for entry in [before, after] {
                match entry {
                    Some(entry) => entry.write(&mut bytes),
                    None => bytes.push(0),
                }
            }
        }
        Some(Self::from_bytes(sha256(&[&bytes])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vector() -> Vec<ChangedPath> {
        vec![
            ChangedPath {
                path: b"vendor/lib".to_vec(),
                before: None,
                after: Some(Entry::submodule(&CommitName::Sha1([0x11; 20]))),
            },
            ChangedPath {
                path: b"a.txt".to_vec(),
                before: Some(Entry::file(false, b"hello\n")),
                after: Some(Entry::file(true, b"hello\n")),
            },
            ChangedPath {
                path: b"src/run".to_vec(),
                before: Some(Entry::file(true, b"hello\n")),
                after: None,
            },
            ChangedPath {
                path: b"docs/link".to_vec(),
                before: None,
                after: Some(Entry::link(b"a.txt")),
            },
        ]
    }

    #[test]
    fn gives_the_test_vector_of_adr_0115_with_its_submodule() {
        assert_eq!(
            EditsDigest::of(vector()).unwrap().to_string(),
            "edits-v1:aaab4a7dcd483f18370c6a2ef54b5f4a2aae6957c0d2135c9b0fca383944369d"
        );
    }

    #[test]
    fn of_two_equal_paths_the_last_counts_and_nothing_changed_has_no_digest() {
        let mut repeated = vector();
        repeated.insert(
            0,
            ChangedPath {
                path: b"a.txt".to_vec(),
                before: None,
                after: Some(Entry::file(false, b"other\n")),
            },
        );
        assert_eq!(EditsDigest::of(repeated), EditsDigest::of(vector()));
        let mut last = vector();
        last.push(ChangedPath {
            path: b"a.txt".to_vec(),
            before: None,
            after: Some(Entry::file(false, b"other\n")),
        });
        assert_ne!(EditsDigest::of(last), EditsDigest::of(vector()));
        assert_eq!(EditsDigest::of(Vec::new()), None);
    }

    #[test]
    fn keeps_each_mode_as_the_folder_stores_it() {
        // A file Git once wrote as `100664` and a submodule under the odd `644`, as imported
        // repositories hold them; computed apart from this code.
        let stored = |digits: &[u8]| Mode::new(digits).unwrap();
        let old = vec![
            ChangedPath {
                path: b"a.txt".to_vec(),
                before: Some(Entry::stored(stored(b"100664"), b"hello\n")),
                after: Some(Entry::file(false, b"hello\n")),
            },
            ChangedPath {
                path: b"vendor/lib".to_vec(),
                before: None,
                after: Some(Entry::stored_submodule(
                    stored(b"644"),
                    &CommitName::Sha1([0x11; 20]),
                )),
            },
        ];
        assert_eq!(
            EditsDigest::of(old.clone()).unwrap().to_string(),
            "edits-v1:9f8ec63ca7fea46b3320b26b8b5300c4dd5d873ba8465b25b056c022926234c2"
        );

        // The control: the same entries under the modes Git writes today give another digest.
        let today = vec![
            ChangedPath {
                path: b"a.txt".to_vec(),
                before: Some(Entry::file(false, b"hello\n")),
                after: Some(Entry::file(false, b"hello\n")),
            },
            ChangedPath {
                path: b"vendor/lib".to_vec(),
                before: None,
                after: Some(Entry::submodule(&CommitName::Sha1([0x11; 20]))),
            },
        ];
        assert_ne!(EditsDigest::of(today), EditsDigest::of(old));
    }

    #[test]
    fn a_mode_is_octal_digits() {
        assert_eq!(Mode::new(b"100664").unwrap().as_bytes(), b"100664");
        assert_eq!(Mode::new(b""), None);
        assert_eq!(Mode::new(b"100648"), None);
    }
}
