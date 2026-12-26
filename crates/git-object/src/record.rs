//! What a caller may record (ADR 0112, §Receiving, recording, reading and laying out): the
//! entries that column "Recorded by a caller" refuses. Receiving keeps them all; recording adds
//! nothing that `git fsck` calls an error, and refuses more than it does where the ADR says so.
//!
//! The names a filesystem reads as `.git`, `.gitmodules` or `.gitattributes` are the ones Git's
//! own `fsck` matches (`is_hfs_dot*` in `utf8.c` and `is_ntfs_dot*` in `path.c`, Git 2.43.0).

use std::fmt;

use crate::{EntryKind, Folder, gitmodules};

/// The longest name of an entry, in bytes.
pub const MAX_NAME: usize = 255;
/// The longest path, its names joined by `/`, in bytes.
pub const MAX_PATH: usize = 4095;
/// The largest `.gitmodules` or `.gitattributes`, in bytes: 8 MiB.
pub const MAX_GIT_FILE: usize = 8 << 20;
/// The length, without its newline, from which a line of `.gitattributes` is refused: Git's
/// `ATTR_MAX_LINE_LENGTH`, which its `fsck` refuses from.
pub const MAX_ATTRIBUTES_LINE: usize = 2048;
/// The largest folder, in bytes: 32 MiB.
pub const MAX_FOLDER: usize = 32 << 20;

/// Why a caller may not record an entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecordError {
    /// The path has no name.
    NoName,
    /// A name is `.git`, or one a filesystem reads as `.git`.
    DotGit,
    /// A name is `.`, `..` or empty.
    DotOrEmpty,
    /// A name holds `/` or a NUL, which end a name in a path or in a folder's bytes.
    Separator,
    /// A name is not UTF-8.
    NotUtf8,
    /// A name is longer than [`MAX_NAME`] bytes.
    NameTooLong,
    /// The path is longer than [`MAX_PATH`] bytes.
    PathTooLong,
    /// A link's target breaks ADR 0107's rule.
    Link(layout_rule::link::TargetError),
    /// `.gitmodules` would be a link or a folder.
    GitmodulesNotFile,
    /// `.gitmodules` names a submodule that is empty or has a part `..` (`gitmodulesName`).
    GitmodulesName,
    /// `.gitmodules` gives a submodule URL that Git disallows (`gitmodulesUrl`).
    GitmodulesUrl,
    /// `.gitmodules` gives a submodule path that starts with `-` (`gitmodulesPath`).
    GitmodulesPath,
    /// `.gitmodules` gives a submodule an update command, a setting that starts with `!`
    /// (`gitmodulesUpdate`).
    GitmodulesUpdate,
    /// `.gitmodules` is not a config file Git reads (`gitmodulesParse`).
    GitmodulesParse {
        /// The line, counted from 1, where reading failed.
        line: usize,
    },
    /// `.gitattributes` would be a folder.
    GitattributesFolder,
    /// A line of `.gitattributes` is [`MAX_ATTRIBUTES_LINE`] bytes or longer.
    GitattributesLine,
    /// `.gitmodules` or `.gitattributes` is larger than [`MAX_GIT_FILE`] bytes.
    GitFileTooLarge,
    /// The entry is a submodule, which a caller may delete and not record.
    Submodule,
    /// The entry is a folder: a folder is made by the entries recorded in it, so an empty one is
    /// never made.
    Folder,
    /// The folder is larger than [`MAX_FOLDER`] bytes.
    FolderTooLarge,
}

impl fmt::Display for RecordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoName => f.write_str("the path has no name"),
            Self::DotGit => f.write_str("a name is one a filesystem reads as `.git`"),
            Self::DotOrEmpty => f.write_str("a name is `.`, `..` or empty"),
            Self::Separator => f.write_str("a name holds `/` or a NUL"),
            Self::NotUtf8 => f.write_str("a name is not UTF-8"),
            Self::NameTooLong => write!(f, "a name is longer than {MAX_NAME} bytes"),
            Self::PathTooLong => write!(f, "the path is longer than {MAX_PATH} bytes"),
            Self::Link(error) => error.fmt(f),
            Self::GitmodulesNotFile => f.write_str("`.gitmodules` would be a link or a folder"),
            Self::GitmodulesName => f.write_str("`.gitmodules` names a submodule Git disallows"),
            Self::GitmodulesUrl => f.write_str("`.gitmodules` gives a submodule URL Git disallows"),
            Self::GitmodulesPath => {
                f.write_str("`.gitmodules` gives a submodule path that starts with `-`")
            }
            Self::GitmodulesUpdate => {
                f.write_str("`.gitmodules` gives a submodule an update command")
            }
            Self::GitmodulesParse { line } => {
                write!(
                    f,
                    "`.gitmodules` is not a config file Git reads: line {line}"
                )
            }
            Self::GitattributesFolder => f.write_str("`.gitattributes` would be a folder"),
            Self::GitattributesLine => write!(
                f,
                "a line of `.gitattributes` is {MAX_ATTRIBUTES_LINE} bytes or longer"
            ),
            Self::GitFileTooLarge => write!(
                f,
                "`.gitmodules` or `.gitattributes` is larger than {MAX_GIT_FILE} bytes"
            ),
            Self::Submodule => f.write_str("a submodule cannot be recorded"),
            Self::Folder => f.write_str("a folder is recorded only through the entries in it"),
            Self::FolderTooLarge => write!(f, "the folder is larger than {MAX_FOLDER} bytes"),
        }
    }
}

impl std::error::Error for RecordError {}

/// Checks that a caller may record an entry of `kind` with `content` at the path whose names are
/// `names`, its folders' and then its own. A link's content is its target.
///
/// # Errors
///
/// The [`RecordError`] of the first rule the path, the kind or the content breaks.
pub fn check_record(names: &[&[u8]], kind: EntryKind, content: &[u8]) -> Result<(), RecordError> {
    let (last, folders) = names.split_last().ok_or(RecordError::NoName)?;
    let mut path_len = 0_usize;
    for name in names {
        check_name(name)?;
        path_len = path_len.saturating_add(name.len());
    }
    if path_len.saturating_add(folders.len()) > MAX_PATH {
        return Err(RecordError::PathTooLong);
    }
    for folder in folders {
        if is_gitmodules(folder) {
            return Err(RecordError::GitmodulesNotFile);
        }
        if is_gitattributes(folder) {
            return Err(RecordError::GitattributesFolder);
        }
    }
    match kind {
        EntryKind::Regular | EntryKind::Executable => {
            if is_gitmodules(last) {
                check_git_file_size(content)?;
                gitmodules::check(content)?;
            }
            if is_gitattributes(last) {
                check_git_file_size(content)?;
                if content
                    .split(|byte| *byte == b'\n')
                    .any(|line| line.len() >= MAX_ATTRIBUTES_LINE)
                {
                    return Err(RecordError::GitattributesLine);
                }
            }
            Ok(())
        }
        EntryKind::Symlink => {
            if is_gitmodules(last) {
                return Err(RecordError::GitmodulesNotFile);
            }
            layout_rule::link::check(content, folders.len()).map_err(RecordError::Link)
        }
        EntryKind::Folder => Err(RecordError::Folder),
        EntryKind::Submodule => Err(RecordError::Submodule),
    }
}

/// Checks that a caller's change may leave `folder` as it is.
///
/// # Errors
///
/// [`RecordError::FolderTooLarge`] where its bytes would be more than [`MAX_FOLDER`].
pub fn check_folder(folder: &Folder) -> Result<(), RecordError> {
    let len = folder.entries().iter().fold(0_usize, |len, entry| {
        len.saturating_add(entry.mode().as_bytes().len())
            .saturating_add(entry.name().len())
            .saturating_add(entry.object().as_bytes().len())
            .saturating_add(2)
    });
    if len > MAX_FOLDER {
        return Err(RecordError::FolderTooLarge);
    }
    Ok(())
}

fn check_name(name: &[u8]) -> Result<(), RecordError> {
    if name.is_empty() || name == b"." || name == b".." {
        return Err(RecordError::DotOrEmpty);
    }
    if name.contains(&b'/') || name.contains(&0) {
        return Err(RecordError::Separator);
    }
    let text = std::str::from_utf8(name).map_err(|_| RecordError::NotUtf8)?;
    if name.len() > MAX_NAME {
        return Err(RecordError::NameTooLong);
    }
    // Git's fsck also reads each part after a backslash as an NTFS name.
    let dot_git = is_hfs_dot(text, "git")
        || is_ntfs_dotgit(name)
        || name
            .split(|byte| *byte == b'\\')
            .skip(1)
            .any(is_ntfs_dotgit);
    if dot_git {
        return Err(RecordError::DotGit);
    }
    Ok(())
}

fn check_git_file_size(content: &[u8]) -> Result<(), RecordError> {
    if content.len() > MAX_GIT_FILE {
        return Err(RecordError::GitFileTooLarge);
    }
    Ok(())
}

/// Whether Git's fsck reads `name` as `.gitmodules`, a part after a backslash included.
fn is_gitmodules(name: &[u8]) -> bool {
    let ntfs = |part: &[u8]| is_ntfs_dot(part, b"gitmodules", b"gi7eba");
    std::str::from_utf8(name).is_ok_and(|text| is_hfs_dot(text, "gitmodules"))
        || ntfs(name)
        || name.split(|byte| *byte == b'\\').skip(1).any(ntfs)
}

/// Whether Git's fsck reads `name` as `.gitattributes`.
fn is_gitattributes(name: &[u8]) -> bool {
    std::str::from_utf8(name).is_ok_and(|text| is_hfs_dot(text, "gitattributes"))
        || is_ntfs_dot(name, b"gitattributes", b"gi7d29")
}

/// HFS+ reads `name` as `.` and `needle`, ignoring case and the code points it ignores
/// (`is_hfs_dot_generic` in Git's `utf8.c`).
fn is_hfs_dot(name: &str, needle: &str) -> bool {
    let mut chars = name.chars().filter(|c| {
        !matches!(
            u32::from(*c),
            0x200c..=0x200f | 0x202a..=0x202e | 0x206a..=0x206f | 0xfeff
        )
    });
    chars.next() == Some('.')
        && needle.chars().all(|wanted| {
            chars
                .next()
                .is_some_and(|c| c.to_ascii_lowercase() == wanted)
        })
        && chars.next().is_none()
}

/// NTFS reads `name` as `.git`: `.git` or `git~1` in any case, then only spaces and dots, up to
/// its end, a `/`, a `\` or a `:` (`is_ntfs_dotgit` in Git's `path.c`).
fn is_ntfs_dotgit(name: &[u8]) -> bool {
    let rest = if let Some(rest) = name.strip_prefix(b".") {
        rest.get(..3)
            .filter(|git| git.eq_ignore_ascii_case(b"git"))
            .and(rest.get(3..))
    } else {
        name.get(..5)
            .filter(|git| {
                git.get(..3).is_some_and(|g| g.eq_ignore_ascii_case(b"git"))
                    && git.get(3..) == Some(b"~1")
            })
            .and(name.get(5..))
    };
    rest.is_some_and(|rest| {
        rest.iter()
            .take_while(|byte| !matches!(byte, b'/' | b'\\' | b':'))
            .all(|byte| matches!(byte, b' ' | b'.'))
    })
}

/// NTFS reads `name` as `.` and `needle`: that name in any case, its short name of six
/// characters and `~1` to `~4`, or a fallback short name of `prefix` and a tilde, then only
/// spaces and dots up to its end or a `:` (`is_ntfs_dot_generic` in Git's `path.c`).
fn is_ntfs_dot(name: &[u8], needle: &[u8], prefix: &[u8]) -> bool {
    let only_spaces_and_periods = |rest: Option<&[u8]>| {
        rest.is_some_and(|rest| {
            rest.iter()
                .take_while(|byte| **byte != b':')
                .all(|byte| matches!(byte, b' ' | b'.'))
        })
    };
    let long = name
        .strip_prefix(b".")
        .and_then(|rest| rest.get(..needle.len()))
        .is_some_and(|head| head.eq_ignore_ascii_case(needle));
    if long {
        return only_spaces_and_periods(name.get(needle.len() + 1..));
    }
    let short = name
        .get(..6)
        .zip(needle.get(..6))
        .is_some_and(|(head, start)| head.eq_ignore_ascii_case(start))
        && name.get(6) == Some(&b'~')
        && name
            .get(7)
            .is_some_and(|digit| (b'1'..=b'4').contains(digit));
    if short {
        return only_spaces_and_periods(name.get(8..));
    }
    is_fallback_short_name(name, prefix) && only_spaces_and_periods(name.get(8..))
}

/// The first eight bytes of `name` are a fallback NTFS short name of `prefix`: up to six of its
/// characters in any case, a `~`, a digit from 1 and digits.
fn is_fallback_short_name(name: &[u8], prefix: &[u8]) -> bool {
    let Some(head) = name.get(..8) else {
        return false;
    };
    let Some(tilde) = head.iter().position(|byte| *byte == b'~') else {
        return false;
    };
    let (start, digits) = head.split_at(tilde);
    tilde <= 6
        && start
            .iter()
            .zip(prefix)
            .all(|(byte, wanted)| byte.is_ascii() && byte.to_ascii_lowercase() == *wanted)
        && digits
            .get(1)
            .is_some_and(|digit| (b'1'..=b'9').contains(digit))
        && digits.iter().skip(2).all(u8::is_ascii_digit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_names_git_reads_as_dot_git() {
        for name in [
            &b".git"[..],
            b".GIT",
            b".Git. . ",
            b".git:stream",
            b"git~1",
            b"GIT~1.",
        ] {
            assert!(is_ntfs_dotgit(name), "{name:?}");
        }
        assert!(is_hfs_dot(".g\u{200c}it", "git"));
        assert!(is_hfs_dot("\u{feff}.GIT", "git"));
        // Control: names close to `.git` that neither filesystem reads as it.
        for name in [&b".gitx"[..], b".gi", b"git~2", b"git", b"x.git", b".git x"] {
            assert!(!is_ntfs_dotgit(name), "{name:?}");
            let text = std::str::from_utf8(name).unwrap();
            assert!(!is_hfs_dot(text, "git"), "{name:?}");
        }
    }

    #[test]
    fn reads_the_short_names_of_dot_gitmodules_and_dot_gitattributes() {
        for name in [
            &b".gitmodules"[..],
            b".GITMODULES ",
            b"gitmod~1",
            b"GITMOD~4",
            b"gi7eba~1",
            b"gi7eb~12",
            b"x\\.gitmodules",
        ] {
            assert!(is_gitmodules(name), "{name:?}");
        }
        for name in [&b".gitattributes"[..], b"gitatt~2", b"gi7d29~9"] {
            assert!(is_gitattributes(name), "{name:?}");
        }
        // Control: the fifth short name, another fallback prefix, and a longer name.
        for name in [
            &b"gitmod~5"[..],
            b"gi7ebb~1",
            b".gitmodulesx",
            b"gi7eba~0",
            b"gi7eba~12",
        ] {
            assert!(!is_gitmodules(name), "{name:?}");
        }
        assert!(!is_gitattributes(b".gitattributes2"));
    }
}
