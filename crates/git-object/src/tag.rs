//! An annotated tag: the object it leads to, that object's type, its other headers and its
//! message.

use crate::header::{self, BuildError, Header, Headers};
use crate::{ObjectFormat, ObjectKind, ObjectName, ParseError, named_line};

/// An annotated tag, kept as the bytes it was read or written as.
///
/// Git's parser asks only that a tag start with the object it leads to and that object's type.
/// Everything after them, the tag's own name and the tagger included, is kept as it is, and read
/// through [`Tag::headers`] and [`Tag::message`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Tag {
    bytes: Vec<u8>,
    object: ObjectName,
    target: ObjectKind,
    rest: usize,
}

impl Tag {
    /// Reads `bytes` as a tag of a repository of `format`.
    ///
    /// # Errors
    ///
    /// [`ParseError::TagObject`] or [`ParseError::TagType`] where the bytes do not start with an
    /// `object` line and a `type` line naming a type.
    pub fn parse(format: ObjectFormat, bytes: Vec<u8>) -> Result<Self, ParseError> {
        let (object, rest) = named_line(&bytes, b"object ", format).ok_or(ParseError::TagObject)?;
        let rest = rest.strip_prefix(b"type ").ok_or(ParseError::TagType)?;
        let end = rest
            .iter()
            .position(|byte| *byte == b'\n')
            .ok_or(ParseError::TagType)?;
        let target = rest
            .get(..end)
            .and_then(ObjectKind::from_git_word)
            .ok_or(ParseError::TagType)?;
        let rest = bytes.len() - rest.len() + end + 1;
        Ok(Self {
            bytes,
            object,
            target,
            rest,
        })
    }

    /// Writes a tag leading to `object` of type `target`, with `headers` in their order after the
    /// `type` line, such as `tag` and `tagger`, then an empty line and `message`, as Git writes
    /// one.
    ///
    /// # Errors
    ///
    /// [`BuildError`] where a header's name or value cannot be written.
    pub fn new(
        object: ObjectName,
        target: ObjectKind,
        headers: &[(&[u8], &[u8])],
        message: &[u8],
    ) -> Result<Self, BuildError> {
        let mut bytes =
            format!("object {}\ntype {}\n", object.to_hex(), target.git_word()).into_bytes();
        let rest = bytes.len();
        header::write(&mut bytes, headers, message)?;
        Ok(Self {
            bytes,
            object,
            target,
            rest,
        })
    }

    /// The object the tag leads to.
    #[must_use]
    pub fn object(&self) -> ObjectName {
        self.object
    }

    /// The type of the object the tag leads to, as its `type` line names it.
    #[must_use]
    pub fn target(&self) -> ObjectKind {
        self.target
    }

    /// The headers after the `type` line, in order: `tag`, `tagger`, and any other.
    #[must_use]
    pub fn headers(&self) -> Headers<'_> {
        Headers::new(self.rest())
    }

    /// The first header named `name`.
    #[must_use]
    pub fn header(&self, name: &[u8]) -> Option<Header<'_>> {
        header::first(self.rest(), name)
    }

    /// The message, a signature at its end included: what follows the empty line after the
    /// headers, or `None` where there is no such line.
    #[must_use]
    pub fn message(&self) -> Option<&[u8]> {
        header::split(self.rest()).1
    }

    /// The tag's bytes, without the Git header.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The tag's bytes, without the Git header.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    fn rest(&self) -> &[u8] {
        self.bytes.get(self.rest..).unwrap_or(&[])
    }
}
