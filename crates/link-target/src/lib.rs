//! The target a symbolic link of format version 1 may hold (ADR 0107). The server, `ch` and the
//! job agent share it: the server refuses to record a link that breaks it, and `ch` and the agent
//! refuse to lay one out, so that no link of a tree leads outside it.
//!
//! A target is a relative path in normal form: zero or more `..` parts, then zero or more names,
//! at least one part in all, separated by single `/`. A name is non-empty, holds no NUL, and is
//! neither `.` nor `..`. The `..` parts climb from the link's directory and may not climb above
//! the repository root. Following such a link from inside the tree never leaves it: a `..` only
//! climbs from a real directory, by no more than its depth, and a name only descends, through a
//! link that keeps to the same rule.

use std::fmt;

/// The longest target, in bytes: one less than the 4096 bytes of Linux's `PATH_MAX`, which counts
/// the terminating NUL.
pub const MAX_TARGET: usize = 4095;

const PARENT: &[u8] = b"..";

/// Why bytes are not a target a link may hold.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TargetError {
    /// The target is empty.
    Empty,
    /// The target is longer than [`MAX_TARGET`] bytes; the length it has.
    TooLong(u64),
    /// The target starts with `/`.
    Absolute,
    /// A part is empty, `.`, or holds NUL, or a `..` follows a name.
    NotNormal,
    /// The `..` parts climb above the repository root.
    Escapes,
}

impl fmt::Display for TargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("a link's target is empty"),
            Self::TooLong(length) => write!(
                f,
                "a link's target of {length} bytes is above the {MAX_TARGET} a link may hold"
            ),
            Self::Absolute => f.write_str("a link's target is absolute"),
            Self::NotNormal => f.write_str(
                "a link's target has an empty or `.` part, a NUL, or a `..` after a name",
            ),
            Self::Escapes => f.write_str("a link's target climbs above the repository root"),
        }
    }
}

impl std::error::Error for TargetError {}

/// Checks `target`, the content of a link whose directory lies `depth` directories below the
/// repository root: 0 for a link at the root.
///
/// # Errors
///
/// The rule of the module that `target` breaks.
pub fn check(target: &[u8], depth: usize) -> Result<(), TargetError> {
    if target.is_empty() {
        return Err(TargetError::Empty);
    }
    if target.len() > MAX_TARGET {
        return Err(TargetError::TooLong(
            u64::try_from(target.len()).unwrap_or(u64::MAX),
        ));
    }
    if target.starts_with(b"/") {
        return Err(TargetError::Absolute);
    }
    let mut climbs = 0_usize;
    let mut named = false;
    for part in target.split(|byte| *byte == b'/') {
        if part.is_empty() || part == b"." || part.contains(&0) {
            return Err(TargetError::NotNormal);
        }
        if part == PARENT {
            if named {
                return Err(TargetError::NotNormal);
            }
            climbs += 1;
        } else {
            named = true;
        }
    }
    if climbs > depth {
        return Err(TargetError::Escapes);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_names_and_leading_climbs_within_the_links_depth() {
        for (target, depth) in [
            (&b"b"[..], 0),
            (b"a/b", 0),
            (b"..", 1),
            (b"../b", 1),
            (b"../../x/y", 2),
            (b"..a/b..", 0),
        ] {
            assert_eq!(check(target, depth), Ok(()), "{target:?} at {depth}");
        }
    }

    #[test]
    fn refuses_a_climb_above_the_root_and_takes_the_same_climb_one_level_down() {
        assert_eq!(check(b"../b", 0), Err(TargetError::Escapes));
        assert_eq!(check(b"../../b", 1), Err(TargetError::Escapes));
        // The control: the same targets from one directory deeper stay inside.
        assert_eq!(check(b"../b", 1), Ok(()));
        assert_eq!(check(b"../../b", 2), Ok(()));
    }

    #[test]
    fn refuses_an_absolute_target_and_takes_it_made_relative() {
        assert_eq!(check(b"/etc/passwd", 5), Err(TargetError::Absolute));
        assert_eq!(check(b"etc/passwd", 5), Ok(()));
    }

    #[test]
    fn refuses_a_target_out_of_normal_form_and_takes_its_normal_form() {
        for target in [
            &b"./b"[..],
            b"a/./b",
            b"a//b",
            b"a/",
            b"a/../b",
            b"s/..",
            b"a\0b",
        ] {
            assert_eq!(check(target, 3), Err(TargetError::NotNormal), "{target:?}");
        }
        for target in [&b"b"[..], b"a/b", b"a"] {
            assert_eq!(check(target, 3), Ok(()), "{target:?}");
        }
    }

    #[test]
    fn refuses_an_empty_target_and_one_above_the_longest() {
        assert_eq!(check(b"", 0), Err(TargetError::Empty));
        let longest = vec![b'a'; MAX_TARGET];
        assert_eq!(check(&longest, 0), Ok(()));
        let longer = vec![b'a'; MAX_TARGET + 1];
        assert_eq!(check(&longer, 0), Err(TargetError::TooLong(4096)));
    }
}
