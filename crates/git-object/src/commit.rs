//! A commit: its folder, its parents, its other headers and its message.

use crate::header::{self, BuildError, Header, Headers};
use crate::{ObjectFormat, ObjectName, ParseError, named_line};

/// A commit, kept as the bytes it was read or written as.
///
/// Git's parser asks only that a commit start with its folder's name and then its parents'.
/// Everything after them is kept as it is, and read through [`Commit::headers`] and
/// [`Commit::message`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Commit {
    bytes: Vec<u8>,
    tree: ObjectName,
    parents: Vec<ObjectName>,
    rest: usize,
}

impl Commit {
    /// Reads `bytes` as a commit of a repository of `format`.
    ///
    /// # Errors
    ///
    /// [`ParseError::CommitTree`] or [`ParseError::CommitParent`] where the bytes do not start
    /// with a `tree` line and the `parent` lines that follow it are not all names.
    pub fn parse(format: ObjectFormat, bytes: Vec<u8>) -> Result<Self, ParseError> {
        let (tree, mut rest) =
            named_line(&bytes, b"tree ", format).ok_or(ParseError::CommitTree)?;
        let mut parents = Vec::new();
        while rest.starts_with(b"parent ") {
            let (parent, after) =
                named_line(rest, b"parent ", format).ok_or(ParseError::CommitParent {
                    index: parents.len(),
                })?;
            parents.push(parent);
            rest = after;
        }
        let rest = bytes.len() - rest.len();
        Ok(Self {
            bytes,
            tree,
            parents,
            rest,
        })
    }

    /// Writes a commit of `tree` and `parents`, with `headers` in their order after the parents,
    /// such as `author` and `committer`, then an empty line and `message`, as Git writes one.
    ///
    /// # Errors
    ///
    /// [`BuildError`] where a header's name or value cannot be written, or where the names are
    /// not all of one format.
    pub fn new(
        tree: ObjectName,
        parents: &[ObjectName],
        headers: &[(&[u8], &[u8])],
        message: &[u8],
    ) -> Result<Self, BuildError> {
        if parents
            .iter()
            .any(|parent| parent.format() != tree.format())
        {
            return Err(BuildError::MixedFormats);
        }
        let mut bytes = format!("tree {}\n", tree.to_hex()).into_bytes();
        for parent in parents {
            bytes.extend_from_slice(format!("parent {}\n", parent.to_hex()).as_bytes());
        }
        let rest = bytes.len();
        header::write(&mut bytes, headers, message)?;
        Ok(Self {
            bytes,
            tree,
            parents: parents.to_vec(),
            rest,
        })
    }

    /// The commit's folder.
    #[must_use]
    pub fn tree(&self) -> ObjectName {
        self.tree
    }

    /// The commit's parents, the first first.
    #[must_use]
    pub fn parents(&self) -> &[ObjectName] {
        &self.parents
    }

    /// The headers after the parents, in order: `author`, `committer`, and any other, such as
    /// `encoding`, `gpgsig` or `mergetag`.
    #[must_use]
    pub fn headers(&self) -> Headers<'_> {
        Headers::new(self.rest())
    }

    /// The first header named `name`.
    #[must_use]
    pub fn header(&self, name: &[u8]) -> Option<Header<'_>> {
        header::first(self.rest(), name)
    }

    /// The message: what follows the empty line after the headers, or `None` where there is no
    /// such line.
    #[must_use]
    pub fn message(&self) -> Option<&[u8]> {
        header::split(self.rest()).1
    }

    /// The commit's bytes, without the Git header.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The commit's bytes, without the Git header.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    fn rest(&self) -> &[u8] {
        self.bytes.get(self.rest..).unwrap_or(&[])
    }
}
