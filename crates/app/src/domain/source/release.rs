//! Release refs: the names `release/<name>` a repository's releasers keep on `main` (ADR 0074).

use std::fmt;
use std::str::FromStr;

use crate::domain::source::address::Address;
use crate::domain::source::path::Path;

/// The longest release or proposal name, in bytes, its separators included.
const MAX_LEN: usize = 100;

/// Why text is not the name of a release or a proposal ref.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RefNameError {
    /// The name is empty or longer than 100 bytes; carries its length.
    Length(usize),
    /// A segment between `/` is empty.
    EmptySegment,
    /// A segment holds a byte other than an ASCII letter, a digit, `.`, `_` or `-`.
    InvalidByte(u8),
    /// The name is one `git check-ref-format` refuses as `refs/tags/<name>`: it holds `..`, a
    /// segment starts with `.` or ends in `.lock`, or it ends in `.`.
    NotGitRef,
}

impl fmt::Display for RefNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length(length) => {
                write!(f, "a ref name is 1 to {MAX_LEN} bytes, not {length}")
            }
            Self::EmptySegment => f.write_str("a ref name has no empty segment"),
            Self::InvalidByte(byte) => write!(
                f,
                "a ref name holds ASCII letters, digits, '.', '_', '-' and '/', not byte \
                 {byte:#04x}"
            ),
            Self::NotGitRef => f.write_str(
                "a new ref name holds no '..', no segment that starts with '.' or ends in \
                 '.lock', and does not end in '.'",
            ),
        }
    }
}

impl std::error::Error for RefNameError {}

/// Checks `text` as the `<name>` of `release/<name>` or `proposal/<name>`.
pub(crate) fn check_ref_name(text: &str) -> Result<(), RefNameError> {
    if text.is_empty() || text.len() > MAX_LEN {
        return Err(RefNameError::Length(text.len()));
    }
    for segment in text.split('/') {
        if segment.is_empty() {
            return Err(RefNameError::EmptySegment);
        }
        if let Some(byte) = segment
            .bytes()
            .find(|byte| !(byte.is_ascii_alphanumeric() || b"._-".contains(byte)))
        {
            return Err(RefNameError::InvalidByte(byte));
        }
    }
    Ok(())
}

/// Checks `text`, already a ref name, as Git checks `refs/tags/<text>` (ADR 0112): no `..`, no
/// segment that starts with `.` or ends in `.lock`, and no `.` at the end. The other rules of
/// `git check-ref-format` are met by every ref name.
pub(crate) fn check_git_ref_format(text: &str) -> Result<(), RefNameError> {
    let refused = text.contains("..")
        || text.ends_with('.')
        || text
            .split('/')
            .any(|segment| segment.starts_with('.') || segment.ends_with(".lock"));
    if refused {
        return Err(RefNameError::NotGitRef);
    }
    Ok(())
}

/// The `<name>` of `release/<name>`: one or more segments separated by `/`, each non-empty and of
/// ASCII letters, digits, `.`, `_` and `-`, at most 100 bytes in all. A release created now must
/// also pass [`ReleaseName::check_new`]; one stored before that rule is still read.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct ReleaseName(String);

impl ReleaseName {
    /// The name as text, without `release/`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Checks the name as one a release may be created under: Git must accept it as a tag.
    ///
    /// # Errors
    ///
    /// [`RefNameError::NotGitRef`] where Git would refuse it.
    pub fn check_new(&self) -> Result<(), RefNameError> {
        check_git_ref_format(&self.0)
    }

    /// Whether one of the two names is a folder of the other, as `v1` is of `v1/hotfix`: Git
    /// cannot hold both as tags.
    #[must_use]
    pub fn nests_with(&self, other: &Self) -> bool {
        let under = |inner: &str, outer: &str| {
            inner
                .strip_prefix(outer)
                .is_some_and(|rest| rest.starts_with('/'))
        };
        under(&self.0, &other.0) || under(&other.0, &self.0)
    }
}

impl FromStr for ReleaseName {
    type Err = RefNameError;

    fn from_str(text: &str) -> Result<Self, RefNameError> {
        check_ref_name(text)?;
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
        assert_eq!("".parse::<ReleaseName>(), Err(RefNameError::Length(0)));
        assert_eq!(
            "a".repeat(101).parse::<ReleaseName>(),
            Err(RefNameError::Length(101))
        );
    }

    #[test]
    fn an_empty_segment_is_refused() {
        for name in ["/v1", "v1/", "api//v1"] {
            assert_eq!(
                name.parse::<ReleaseName>(),
                Err(RefNameError::EmptySegment),
                "{name}"
            );
        }
    }

    #[test]
    fn a_new_name_git_refuses_is_refused_and_a_stored_one_is_still_read() {
        for text in [
            "v1..2",
            "a.lock",
            ".x",
            "v1.",
            "api/.x",
            "api/a.lock",
            "a.lock/b",
        ] {
            let name: ReleaseName = text.parse().unwrap();
            assert_eq!(name.check_new(), Err(RefNameError::NotGitRef), "{text}");
        }
        for text in ["v1.2", "a.locks", "x.x", "v1.0", "a.lock-b", "_x", "-x"] {
            let name: ReleaseName = text.parse().unwrap();
            assert_eq!(name.check_new(), Ok(()), "{text}");
        }
    }

    #[test]
    fn a_name_nests_with_its_folders_and_what_is_under_it() {
        let v1: ReleaseName = "v1".parse().unwrap();
        for text in ["v1/hotfix", "v1/a/b"] {
            let other: ReleaseName = text.parse().unwrap();
            assert!(v1.nests_with(&other), "{text}");
            assert!(other.nests_with(&v1), "{text}");
        }
        for text in ["v1", "v10", "v1-hotfix", "v", "api/v1"] {
            let other: ReleaseName = text.parse().unwrap();
            assert!(!v1.nests_with(&other), "{text}");
        }
    }

    #[test]
    fn another_byte_is_refused() {
        assert_eq!(
            "v 1".parse::<ReleaseName>(),
            Err(RefNameError::InvalidByte(b' '))
        );
        assert_eq!(
            "v1@x".parse::<ReleaseName>(),
            Err(RefNameError::InvalidByte(b'@'))
        );
    }

    #[test]
    fn a_name_reads_back_as_written() {
        let name: ReleaseName = "api/v1.2".parse().unwrap();

        assert_eq!(name.as_str(), "api/v1.2");
    }

    #[test]
    fn each_refusal_says_what_a_name_is() {
        assert_eq!(
            RefNameError::Length(101).to_string(),
            "a ref name is 1 to 100 bytes, not 101"
        );
        assert_eq!(
            RefNameError::EmptySegment.to_string(),
            "a ref name has no empty segment"
        );
        assert_eq!(
            RefNameError::InvalidByte(b'@').to_string(),
            "a ref name holds ASCII letters, digits, '.', '_', '-' and '/', not byte 0x40"
        );
        assert_eq!(
            RefNameError::NotGitRef.to_string(),
            "a new ref name holds no '..', no segment that starts with '.' or ends in '.lock', \
             and does not end in '.'"
        );
    }
}
