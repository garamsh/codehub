//! The header lines of a commit or a tag after the lines each type starts with, and its message.
//!
//! A header is a line `<name> <value>`, or `<name>` alone, and a value of several lines goes on
//! in lines that start with a space, as a signature and a `mergetag` do. The headers end at the
//! first empty line, and the message is what follows it.

use std::fmt;

/// A header of a commit or a tag, read from its bytes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Header<'a> {
    name: &'a [u8],
    value: Vec<u8>,
}

impl<'a> Header<'a> {
    /// The header's name, such as `author`, `gpgsig` or `mergetag`.
    #[must_use]
    pub fn name(&self) -> &'a [u8] {
        self.name
    }

    /// The header's value: its lines joined by newlines, each line after the first without the
    /// space it starts with, and no newline at the end.
    #[must_use]
    pub fn value(&self) -> &[u8] {
        &self.value
    }
}

/// The headers of a commit or a tag, in the order its bytes hold them.
#[derive(Clone, Debug)]
pub struct Headers<'a> {
    lines: &'a [u8],
}

impl<'a> Headers<'a> {
    pub(crate) fn new(rest: &'a [u8]) -> Self {
        Self {
            lines: split(rest).0,
        }
    }
}

impl<'a> Iterator for Headers<'a> {
    type Item = Header<'a>;

    fn next(&mut self) -> Option<Header<'a>> {
        let (line, mut rest) = next_line(self.lines)?;
        let (name, first) = match line.iter().position(|byte| *byte == b' ') {
            Some(space) => (
                line.get(..space).unwrap_or(&[]),
                line.get(space + 1..).unwrap_or(&[]),
            ),
            None => (line, &[][..]),
        };
        let mut value = first.to_vec();
        while let Some(continued) = rest.strip_prefix(b" ") {
            let (more, after) = next_line(continued).unwrap_or((continued, &[]));
            value.push(b'\n');
            value.extend_from_slice(more);
            rest = after;
        }
        self.lines = rest;
        Some(Header { name, value })
    }
}

/// The first line of `bytes` without its newline, and what follows it; `None` where `bytes` is
/// empty.
fn next_line(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    if bytes.is_empty() {
        return None;
    }
    Some(match bytes.iter().position(|byte| *byte == b'\n') {
        Some(end) => (
            bytes.get(..end).unwrap_or(&[]),
            bytes.get(end + 1..).unwrap_or(&[]),
        ),
        None => (bytes, &[]),
    })
}

/// The header lines of `rest`, each with its newline, and the message after the empty line that
/// ends them, if there is one.
pub(crate) fn split(rest: &[u8]) -> (&[u8], Option<&[u8]>) {
    if let Some(message) = rest.strip_prefix(b"\n") {
        return (&[], Some(message));
    }
    match rest.windows(2).position(|pair| pair == b"\n\n") {
        Some(end) => (rest.get(..=end).unwrap_or(&[]), rest.get(end + 2..)),
        None => (rest, None),
    }
}

/// The value of the first header of `rest` named `name`.
pub(crate) fn first<'a>(rest: &'a [u8], name: &[u8]) -> Option<Header<'a>> {
    Headers::new(rest).find(|header| header.name() == name)
}

/// Writes `headers`, an empty line and `message` after `bytes`, as Git writes them.
pub(crate) fn write(
    bytes: &mut Vec<u8>,
    headers: &[(&[u8], &[u8])],
    message: &[u8],
) -> Result<(), BuildError> {
    for (name, value) in headers {
        if name.is_empty() || name.iter().any(|byte| matches!(byte, b' ' | b'\n' | 0)) {
            return Err(BuildError::HeaderName);
        }
        if value.contains(&0) {
            return Err(BuildError::Nul);
        }
        bytes.extend_from_slice(name);
        for (index, line) in value.split(|byte| *byte == b'\n').enumerate() {
            if index > 0 || !value.is_empty() {
                bytes.push(b' ');
            }
            bytes.extend_from_slice(line);
            bytes.push(b'\n');
        }
    }
    bytes.push(b'\n');
    bytes.extend_from_slice(message);
    Ok(())
}

/// Why a commit or a tag could not be written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BuildError {
    /// A header's name is empty, or holds a space, a newline or a NUL.
    HeaderName,
    /// A header's value holds a NUL.
    Nul,
    /// The names given are not all of one format.
    MixedFormats,
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::HeaderName => "a header's name is empty or holds a space, a newline or a NUL",
            Self::Nul => "a header's value holds a NUL",
            Self::MixedFormats => "the names of an object are not all of one format",
        })
    }
}

impl std::error::Error for BuildError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(rest: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        Headers::new(rest)
            .map(|header| (header.name().to_vec(), header.value().to_vec()))
            .collect()
    }

    #[test]
    fn joins_the_lines_of_a_value_and_stops_at_the_message() {
        let rest = b"author A\ngpgsig one\n \n two\nencoding\n\nmessage\n\nmore\n";
        assert_eq!(
            read(rest),
            vec![
                (b"author".to_vec(), b"A".to_vec()),
                (b"gpgsig".to_vec(), b"one\n\ntwo".to_vec()),
                (b"encoding".to_vec(), b"".to_vec()),
            ]
        );
        assert_eq!(split(rest).1, Some(&b"message\n\nmore\n"[..]));
    }

    #[test]
    fn tells_no_message_from_an_empty_one() {
        assert_eq!(split(b"author A\n"), (&b"author A\n"[..], None));
        assert_eq!(split(b"author A\n\n"), (&b"author A\n"[..], Some(&b""[..])));
        assert_eq!(split(b"\nmessage"), (&b""[..], Some(&b"message"[..])));
    }

    #[test]
    fn writes_what_it_reads() {
        let headers: [(&[u8], &[u8]); 3] = [
            (b"author", b"A"),
            (b"gpgsig", b"one\n\ntwo"),
            (b"encoding", b""),
        ];
        let mut bytes = Vec::new();
        write(&mut bytes, &headers, b"message\n").unwrap();
        assert_eq!(
            bytes,
            b"author A\ngpgsig one\n \n two\nencoding\n\nmessage\n"
        );
        assert_eq!(
            read(&bytes),
            headers
                .iter()
                .map(|(name, value)| (name.to_vec(), value.to_vec()))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            write(&mut Vec::new(), &[(b"two words", b"")], b""),
            Err(BuildError::HeaderName)
        );
        assert_eq!(
            write(&mut Vec::new(), &[(b"name", b"a\0b")], b""),
            Err(BuildError::Nul)
        );
    }
}
