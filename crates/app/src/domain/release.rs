//! Release refs: the names `release/<name>` a repository's releasers keep on `main` (ADR 0074).

use std::fmt;
use std::str::FromStr;

use crate::domain::address::Address;
use crate::domain::path::Path;

/// The longest release name, in bytes, its separators included.
const MAX_LEN: usize = 100;

/// Why text is not a release name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReleaseNameError {
    /// The name is empty or longer than 100 bytes; carries its length.
    Length(usize),
    /// A segment between `/` is empty.
    EmptySegment,
    /// A segment holds a byte other than an ASCII letter, a digit, `.`, `_` or `-`.
    InvalidByte(u8),
}

impl fmt::Display for ReleaseNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length(length) => {
                write!(f, "a release name is 1 to {MAX_LEN} bytes, not {length}")
            }
            Self::EmptySegment => f.write_str("a release name has no empty segment"),
            Self::InvalidByte(byte) => write!(
                f,
                "a release name holds ASCII letters, digits, '.', '_', '-' and '/', not byte \
                 {byte:#04x}"
            ),
        }
    }
}

impl std::error::Error for ReleaseNameError {}

/// The `<name>` of `release/<name>`: one or more segments separated by `/`, each non-empty and of
/// ASCII letters, digits, `.`, `_` and `-`, at most 100 bytes in all.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct ReleaseName(String);

impl ReleaseName {
    /// The name as text, without `release/`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for ReleaseName {
    type Err = ReleaseNameError;

    fn from_str(text: &str) -> Result<Self, ReleaseNameError> {
        if text.is_empty() || text.len() > MAX_LEN {
            return Err(ReleaseNameError::Length(text.len()));
        }
        for segment in text.split('/') {
            if segment.is_empty() {
                return Err(ReleaseNameError::EmptySegment);
            }
            if let Some(byte) = segment
                .bytes()
                .find(|byte| !(byte.is_ascii_alphanumeric() || b"._-".contains(byte)))
            {
                return Err(ReleaseNameError::InvalidByte(byte));
            }
        }
        Ok(Self(text.to_owned()))
    }
}

impl fmt::Display for ReleaseName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One release ref of a repository.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ReleaseRef {
    /// Its name under `release/`.
    pub name: ReleaseName,
    /// The changeset of `main` it points at.
    pub target: Address,
    /// The folder whose last-green bounds its moves, named at creation and kept; where `None`,
    /// the repository's `last-green` bounds them.
    pub folder: Option<Path>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_segments_of_letters_digits_dots_underscores_and_hyphens() {
        for name in ["v1", "api/v1.2.3", "A_b-C/0", &"a".repeat(100)] {
            assert_eq!(
                name.parse::<ReleaseName>().map(|n| n.to_string()),
                Ok(name.to_owned())
            );
        }
    }

    #[test]
    fn an_empty_or_overlong_name_is_refused() {
        assert_eq!(
            "".parse::<ReleaseName>(),
            Err(ReleaseNameError::Length(0))
        );
        assert_eq!(
            "a".repeat(101).parse::<ReleaseName>(),
            Err(ReleaseNameError::Length(101))
        );
    }

    #[test]
    fn an_empty_segment_is_refused() {
        for name in ["/v1", "v1/", "api//v1"] {
            assert_eq!(
                name.parse::<ReleaseName>(),
                Err(ReleaseNameError::EmptySegment),
                "{name}"
            );
        }
    }

    #[test]
    fn another_byte_is_refused() {
        assert_eq!(
            "v 1".parse::<ReleaseName>(),
            Err(ReleaseNameError::InvalidByte(b' '))
        );
        assert_eq!(
            "v1@x".parse::<ReleaseName>(),
            Err(ReleaseNameError::InvalidByte(b'@'))
        );
    }
}
