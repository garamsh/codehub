//! A file as a changeset or a tree names it: its kind and its content's address.

use super::address::Address;
use super::encoding::{
    CHUNKED_EXECUTABLE_FILE, CHUNKED_FILE, DecodeError, EXECUTABLE_FILE, EncodeError, FILE, Reader,
    SYMLINK, Writer,
};

/// The file kind: a file with or without the executable bit, which is the only mode, or a
/// symbolic link (ADR 0107).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileKind {
    /// A file without the executable bit.
    Regular,
    /// A file with the executable bit.
    Executable,
    /// A symbolic link, whose content is its target. It is never chunked.
    Symlink,
}

/// A file: its mode, how its content is stored and the content's address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct File {
    /// The file mode.
    pub kind: FileKind,
    /// Whether the content is stored as chunks (ADR 0082).
    pub chunked: bool,
    /// The address of the file's content: of its blob, or of its chunk list where `chunked`.
    pub content: Address,
}

impl File {
    /// Reads the content's address of a file whose entry-kind byte, already read, is `code`.
    pub(crate) fn decode(code: u8, reader: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let (kind, chunked) = match code {
            FILE => (FileKind::Regular, false),
            EXECUTABLE_FILE => (FileKind::Executable, false),
            CHUNKED_FILE => (FileKind::Regular, true),
            CHUNKED_EXECUTABLE_FILE => (FileKind::Executable, true),
            SYMLINK => (FileKind::Symlink, false),
            other => return Err(DecodeError::UnexpectedEntryKind(other)),
        };
        Ok(Self {
            kind,
            chunked,
            content: reader.address()?,
        })
    }

    /// Writes the entry-kind byte, then the content's address.
    ///
    /// # Errors
    ///
    /// [`EncodeError::ChunkedSymlink`] for a chunked symbolic link, which has no entry kind.
    pub(crate) fn encode(&self, writer: &mut Writer) -> Result<(), EncodeError> {
        writer.u8(match (self.kind, self.chunked) {
            (FileKind::Regular, false) => FILE,
            (FileKind::Executable, false) => EXECUTABLE_FILE,
            (FileKind::Regular, true) => CHUNKED_FILE,
            (FileKind::Executable, true) => CHUNKED_EXECUTABLE_FILE,
            (FileKind::Symlink, false) => SYMLINK,
            (FileKind::Symlink, true) => return Err(EncodeError::ChunkedSymlink),
        });
        writer.address(&self.content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::source::encoding::TREE_KIND;

    #[test]
    fn encodes_each_form_under_its_entry_kind() {
        let content = Address::of(b"a");
        for (kind, chunked, code) in [
            (FileKind::Regular, false, 1),
            (FileKind::Executable, false, 2),
            (FileKind::Regular, true, 4),
            (FileKind::Executable, true, 5),
            (FileKind::Symlink, false, 6),
        ] {
            let file = File {
                kind,
                chunked,
                content,
            };
            let mut writer = Writer::new(TREE_KIND);
            file.encode(&mut writer).expect("encodable");
            let bytes = writer.finish();
            let mut reader = Reader::open(&bytes, TREE_KIND).expect("a header");

            assert_eq!(reader.u8(), Ok(code));
            assert_eq!(File::decode(code, &mut reader), Ok(file));
        }
    }

    #[test]
    fn refuses_to_encode_a_chunked_symlink_and_encodes_it_whole() {
        let content = Address::of(b"target");
        let encode = |chunked| {
            let file = File {
                kind: FileKind::Symlink,
                chunked,
                content,
            };
            file.encode(&mut Writer::new(TREE_KIND))
        };
        assert_eq!(encode(true), Err(EncodeError::ChunkedSymlink));
        // The control: the same link stored whole has an encoding.
        assert_eq!(encode(false), Ok(()));
    }

    #[test]
    fn refuses_the_entry_kind_after_the_symlink() {
        let header = Writer::new(TREE_KIND).finish();
        let mut reader = Reader::open(&header, TREE_KIND).expect("a header");
        assert_eq!(
            File::decode(0x07, &mut reader),
            Err(DecodeError::UnexpectedEntryKind(0x07))
        );
    }
}
