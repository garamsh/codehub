//! The digest of what a version changes against its first parent (ADR 0115, "The digest of the
//! edits").

use std::collections::BTreeMap;

use super::digest::{CommitName, EditsDigest, sha256};

/// What a folder holds at a path: a file, a link or a submodule. A folder is not an entry here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    /// A file, by the SHA-256 of its bytes.
    File {
        /// Whether it is executable, `100755`, or not, `100644`.
        executable: bool,
        /// The SHA-256 of its bytes.
        sha256: [u8; 32],
    },
    /// A link, `120000`, by the SHA-256 of the bytes it points to.
    Link {
        /// The SHA-256 of its target's bytes.
        sha256: [u8; 32],
    },
    /// A submodule, `160000`, by the name it is pinned by.
    Submodule(CommitName),
}

impl Entry {
    /// A file or a link of `bytes`.
    #[must_use]
    pub fn file(executable: bool, bytes: &[u8]) -> Self {
        Self::File {
            executable,
            sha256: sha256(&[bytes]),
        }
    }

    /// A link whose target is `target`.
    #[must_use]
    pub fn link(target: &[u8]) -> Self {
        Self::Link {
            sha256: sha256(&[target]),
        }
    }

    /// The mode as the folder stores it.
    const fn mode(&self) -> &'static [u8] {
        match self {
            Self::File {
                executable: false, ..
            } => b"100644",
            Self::File {
                executable: true, ..
            } => b"100755",
            Self::Link { .. } => b"120000",
            Self::Submodule(_) => b"160000",
        }
    }

    /// The mode, a zero byte, and the 32 bytes that stand for the content.
    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.mode());
        out.push(0);
        match self {
            Self::File { sha256, .. } | Self::Link { sha256 } => out.extend_from_slice(sha256),
            Self::Submodule(name) => {
                out.extend_from_slice(&sha256(&[name.to_string().as_bytes()]));
            }
        }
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
                after: Some(Entry::Submodule(CommitName::Sha1([0x11; 20]))),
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
}
