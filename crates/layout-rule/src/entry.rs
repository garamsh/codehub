//! What becomes of each entry of a tree when `ch` or the job agent lays it out: the last column of
//! ADR 0112's table "Receiving, recording, reading and laying out". An entry that is not safe to
//! write is held back and reported, and the rest is laid out; an entry held back is not a
//! deletion. Each function answers one or more rows of the table, and none reads the filesystem:
//! whether it takes a name for one it holds is [`crate::disk::taken`]'s.

use std::fmt;

use crate::link::{self, TargetError};

/// The longest name a filesystem takes, in bytes.
pub const MAX_NAME: usize = 255;

/// The longest path, in bytes: one less than the 4096 bytes of Linux's `PATH_MAX`, which counts the
/// terminating NUL.
pub const MAX_PATH: usize = 4095;

/// The name Git keeps its own state under, which no laid-out entry may take.
const DOT_GIT: &[u8] = b".git";

/// The short name Windows may give `.git`.
const SHORT_DOT_GIT: &[u8] = b"git~1";

/// What an entry is, as Git reads its mode.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// A regular file.
    File,
    /// A regular file its owner may execute.
    Executable,
    /// A symbolic link.
    Link,
    /// A folder.
    Folder,
    /// A submodule: a commit of another repository.
    Submodule,
}

impl Kind {
    /// The kind Git reads `mode` as, a mode it no longer writes included: by its type bits, a
    /// regular file, executable where its owner may execute it; a link; a folder; and anything
    /// else a submodule, `644` without a type among them.
    #[must_use]
    pub const fn of_mode(mode: u32) -> Self {
        match mode & 0o170_000 {
            0o100_000 if mode & 0o100 != 0 => Self::Executable,
            0o100_000 => Self::File,
            0o120_000 => Self::Link,
            0o040_000 => Self::Folder,
            _ => Self::Submodule,
        }
    }
}

/// Why an entry is held back.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HeldBack {
    /// A part of its path is `.git`, or a name a filesystem reads as `.git`.
    DotGit,
    /// A part of its path is empty, `.` or `..`, or holds `/` or NUL, so no path names it.
    NotAName,
    /// A part of its path is above [`MAX_NAME`] bytes, or the path above [`MAX_PATH`].
    TooLong,
    /// It is a link whose target breaks ADR 0107's rule.
    Link(TargetError),
    /// The filesystem takes its name, or a folder's above it, for one it already holds: equal but
    /// for case or Unicode form, on a filesystem that folds them.
    Taken,
    /// Its name is not UTF-8, and the filesystem would not take it.
    Unwritable,
    /// A folder above it is a link, so writing it would write through the link.
    ThroughALink,
}

impl fmt::Display for HeldBack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DotGit => f.write_str("a part of its path is `.git` or a name read as `.git`"),
            Self::NotAName => {
                f.write_str("a part of its path is empty, `.` or `..`, or holds `/` or NUL")
            }
            Self::TooLong => write!(
                f,
                "a part of its path is above {MAX_NAME} bytes, or the path above {MAX_PATH}"
            ),
            Self::Link(error) => write!(f, "{error}"),
            Self::Taken => f.write_str(
                "the filesystem takes its name for one already laid out, equal but for case or \
                 Unicode form",
            ),
            Self::Unwritable => f.write_str("its name is not UTF-8 and the filesystem refused it"),
            Self::ThroughALink => f.write_str("a folder above it is a symbolic link"),
        }
    }
}

/// What becomes of an entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Layout {
    /// It is written as an entry of this kind: [`Kind::File`], [`Kind::Executable`] or
    /// [`Kind::Link`].
    Write(Kind),
    /// It is a folder, made where an entry below it is laid out; see [`folder_laid_out`].
    Folder,
    /// It is a submodule, laid out as an empty directory with a notice naming the commit it pins.
    EmptyDirectory,
    /// It is not written; the caller reports it, and lays out the rest.
    HoldBack(HeldBack),
}

/// What becomes of the entry at `path`, its parts from the repository's root, of `kind`, holding
/// `target` where it is a link. A link's target not yet known, `None`, is not judged, so that a
/// caller can hold an entry back before fetching it and judge the target once fetched.
///
/// The rows it answers: `.git` and names read as it, `.`, `..`, an empty name and one holding `/`
/// are held back; a name above [`MAX_NAME`] bytes or a path above [`MAX_PATH`] is held back; a mode
/// Git no longer writes is laid out as the kind it reads it as ([`Kind::of_mode`]); a link breaking
/// ADR 0107's target rule is held back; `.gitmodules` and `.gitattributes` are laid out as any entry
/// of their kind, whatever they hold; a submodule is an empty directory; entries out of Git's order
/// and names not in UTF-8 are written, the latter where the filesystem takes them
/// ([`after_failed_write`]).
#[must_use]
pub fn lay_out(path: &[&[u8]], kind: Kind, target: Option<&[u8]>) -> Layout {
    lay_out_by(path, kind, target, true)
}

/// [`lay_out`] for an entry of a check's build cache, `path` its parts from the cache's path: a
/// cache is not the repository's tree but what the check made, and a Git checkout kept in it needs
/// its `.git`, so `.git` and the names read as it are laid out. The other rows hold, so that no
/// entry is written outside its place.
#[must_use]
pub fn lay_out_in_cache(path: &[&[u8]], kind: Kind, target: Option<&[u8]>) -> Layout {
    lay_out_by(path, kind, target, false)
}

/// [`lay_out`], holding back `.git` and the names read as it only where `dot_git` says so.
fn lay_out_by(path: &[&[u8]], kind: Kind, target: Option<&[u8]>, dot_git: bool) -> Layout {
    if let Err(held) = check_path(path, dot_git) {
        return Layout::HoldBack(held);
    }
    match kind {
        Kind::File | Kind::Executable => Layout::Write(kind),
        Kind::Link => {
            let depth = path.len().saturating_sub(1);
            match target.map(|target| link::check(target, depth)) {
                Some(Err(error)) => Layout::HoldBack(HeldBack::Link(error)),
                Some(Ok(())) | None => Layout::Write(Kind::Link),
            }
        }
        Kind::Folder => Layout::Folder,
        Kind::Submodule => Layout::EmptyDirectory,
    }
}

/// Whether a folder is laid out: one left empty is not, since nothing below it is written.
#[must_use]
pub const fn folder_laid_out(empty: bool) -> bool {
    !empty
}

/// Which of one folder's `names`, in the tree's order, are laid out: of a name held more than once,
/// the last, as `git clone` writes it (ADR 0112).
#[must_use]
pub fn laid_out_names(names: &[&[u8]]) -> Vec<bool> {
    names
        .iter()
        .enumerate()
        .map(|(at, name)| {
            names
                .get(at + 1..)
                .is_none_or(|later| !later.contains(name))
        })
        .collect()
}

/// What a failed write of the entry `name` means: held back where the name is not UTF-8, which
/// the filesystem refused to take; `None` where the name is UTF-8, so that the failure is the
/// write's own.
#[must_use]
pub fn after_failed_write(name: &[u8]) -> Option<HeldBack> {
    std::str::from_utf8(name)
        .is_err()
        .then_some(HeldBack::Unwritable)
}

/// Checks each part of `path` and its length, and whether a part reads as `.git` where `dot_git`
/// says so.
fn check_path(path: &[&[u8]], dot_git: bool) -> Result<(), HeldBack> {
    if path.is_empty() {
        return Err(HeldBack::NotAName);
    }
    let mut length = path.len() - 1;
    for part in path {
        if part.is_empty()
            || *part == b"."
            || *part == b".."
            || part.contains(&b'/')
            || part.contains(&0)
        {
            return Err(HeldBack::NotAName);
        }
        if dot_git && reads_as_dot_git(part) {
            return Err(HeldBack::DotGit);
        }
        if part.len() > MAX_NAME {
            return Err(HeldBack::TooLong);
        }
        length += part.len();
    }
    if length > MAX_PATH {
        return Err(HeldBack::TooLong);
    }
    Ok(())
}

/// Whether some filesystem reads `name` as `.git`, as Git's own checks do: without regard to
/// ASCII case; on NTFS with trailing spaces and dots, an alternate stream after `:`, or as the
/// short name `git~1`; on HFS+ with the code points it ignores anywhere in the name.
#[must_use]
pub fn reads_as_dot_git(name: &[u8]) -> bool {
    ntfs_dot_git(name) || hfs_dot_git(name)
}

/// `.git` or `git~1` as NTFS reads it: case aside, followed by nothing but spaces and dots, or by
/// `:` and a stream's name.
fn ntfs_dot_git(name: &[u8]) -> bool {
    let rest = [DOT_GIT, SHORT_DOT_GIT].iter().find_map(|stem| {
        let head = name.get(..stem.len())?;
        head.eq_ignore_ascii_case(stem)
            .then(|| name.get(stem.len()..).unwrap_or_default())
    });
    rest.is_some_and(|rest| {
        let kept = rest
            .iter()
            .position(|byte| *byte != b' ' && *byte != b'.')
            .map_or(&[][..], |at| rest.get(at..).unwrap_or_default());
        kept.is_empty() || kept.first() == Some(&b':')
    })
}

/// `.git` as HFS+ reads it: case aside, with the code points it ignores removed.
fn hfs_dot_git(name: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(name) else {
        return false;
    };
    let mut kept = text.chars().filter(|character| !hfs_ignored(*character));
    let mut expected = ".git".chars();
    loop {
        match (kept.next(), expected.next()) {
            (None, None) => return true,
            (Some(found), Some(wanted)) if found.eq_ignore_ascii_case(&wanted) => {}
            _ => return false,
        }
    }
}

/// The code points HFS+ ignores when it compares names.
const fn hfs_ignored(character: char) -> bool {
    matches!(
        character,
        '\u{200C}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{206A}'..='\u{206F}' | '\u{FEFF}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(path: &str) -> Vec<&[u8]> {
        path.split('/').map(str::as_bytes).collect()
    }

    fn of(path: &str, kind: Kind) -> Layout {
        lay_out(&parts(path), kind, None)
    }

    #[test]
    fn dot_git_and_the_names_a_filesystem_reads_as_it_are_held_back() {
        for name in [
            ".git",
            ".GIT",
            ".Git",
            ".git.",
            ".git ",
            ".git . ",
            ".git::$INDEX_ALLOCATION",
            "git~1",
            "GIT~1",
            ".g\u{200C}it",
            "\u{FEFF}.git",
            ".gi\u{206F}T",
        ] {
            assert_eq!(
                of(&format!("src/{name}/config"), Kind::File),
                Layout::HoldBack(HeldBack::DotGit),
                "{name:?}"
            );
        }
        for name in [
            ".gitignore",
            ".gitmodules",
            "git",
            ".git~1",
            ".gitx",
            "x.git",
        ] {
            assert_eq!(of(name, Kind::File), Layout::Write(Kind::File), "{name:?}");
        }
    }

    #[test]
    fn a_cache_lays_out_dot_git_and_holds_back_what_leaves_its_place() {
        let cached = |path: &str, kind, target| lay_out_in_cache(&parts(path), kind, target);
        assert_eq!(
            cached("checkouts/dep/.git/HEAD", Kind::File, None),
            Layout::Write(Kind::File)
        );
        assert_eq!(
            cached("checkouts/dep/.GIT", Kind::Link, Some(b"../x")),
            Layout::Write(Kind::Link)
        );
        // The control: the same path is held back in the repository's tree.
        assert_eq!(
            of("checkouts/dep/.git/HEAD", Kind::File),
            Layout::HoldBack(HeldBack::DotGit)
        );
        assert_eq!(
            cached("dep/.git/..", Kind::File, None),
            Layout::HoldBack(HeldBack::NotAName)
        );
        assert_eq!(
            cached(
                &format!(".git/{}", "x".repeat(MAX_NAME + 1)),
                Kind::File,
                None
            ),
            Layout::HoldBack(HeldBack::TooLong)
        );
        assert!(matches!(
            cached(".git/out", Kind::Link, Some(b"../../etc")),
            Layout::HoldBack(HeldBack::Link(_))
        ));
    }

    #[test]
    fn a_name_no_path_can_name_is_held_back() {
        for path in [
            &[&b"a"[..], b"."][..],
            &[b".."],
            &[b""],
            &[b"a/b"],
            &[b"a\0"],
            &[],
        ] {
            assert_eq!(
                lay_out(path, Kind::File, None),
                Layout::HoldBack(HeldBack::NotAName),
                "{path:?}"
            );
        }
    }

    #[test]
    fn of_a_name_twice_in_a_folder_the_last_is_laid_out() {
        assert_eq!(
            laid_out_names(&[b"a", b"b", b"a", b"c", b"a"]),
            [false, true, false, true, true]
        );
    }

    #[test]
    fn entries_out_of_gits_order_are_each_laid_out() {
        assert_eq!(laid_out_names(&[b"b", b"a"]), [true, true]);
        assert_eq!(of("b", Kind::File), Layout::Write(Kind::File));
        assert_eq!(of("a", Kind::File), Layout::Write(Kind::File));
    }

    #[test]
    fn names_equal_but_for_case_or_form_are_each_written_for_the_filesystem_to_judge() {
        // The rule writes both; `disk::taken` holds back the one the filesystem folds.
        for name in ["README", "readme", "caf\u{e9}", "cafe\u{301}"] {
            assert_eq!(of(name, Kind::File), Layout::Write(Kind::File), "{name:?}");
        }
        assert_eq!(laid_out_names(&[b"README", b"readme"]), [true, true]);
    }

    #[test]
    fn a_name_not_in_utf8_is_written_and_held_back_only_where_its_write_fails() {
        let name: &[u8] = b"caf\xe9";
        assert_eq!(
            lay_out(&[name], Kind::File, None),
            Layout::Write(Kind::File)
        );
        assert_eq!(after_failed_write(name), Some(HeldBack::Unwritable));
        assert_eq!(after_failed_write(b"cafe"), None);
    }

    #[test]
    fn a_name_above_255_bytes_or_a_path_above_4095_is_held_back() {
        let longest = "n".repeat(MAX_NAME);
        assert_eq!(of(&longest, Kind::File), Layout::Write(Kind::File));
        let longer = "n".repeat(MAX_NAME + 1);
        assert_eq!(of(&longer, Kind::File), Layout::HoldBack(HeldBack::TooLong));
        // 32 names of 127 bytes and their 31 separators make 4095 bytes; one more name, of names
        // each within the limit, is above.
        let name = "n".repeat(127);
        let deepest = vec![name.as_str(); 32].join("/");
        assert_eq!(deepest.len(), MAX_PATH);
        assert_eq!(of(&deepest, Kind::File), Layout::Write(Kind::File));
        let deeper = format!("{deepest}/x");
        assert_eq!(of(&deeper, Kind::File), Layout::HoldBack(HeldBack::TooLong));
    }

    #[test]
    fn a_mode_git_no_longer_writes_is_laid_out_as_the_kind_git_reads() {
        assert_eq!(Kind::of_mode(0o100_644), Kind::File);
        assert_eq!(Kind::of_mode(0o100_664), Kind::File);
        assert_eq!(Kind::of_mode(0o100_600), Kind::File);
        assert_eq!(Kind::of_mode(0o100_755), Kind::Executable);
        assert_eq!(Kind::of_mode(0o100_775), Kind::Executable);
        assert_eq!(Kind::of_mode(0o120_000), Kind::Link);
        assert_eq!(Kind::of_mode(0o040_000), Kind::Folder);
        assert_eq!(Kind::of_mode(0o160_000), Kind::Submodule);
        assert_eq!(Kind::of_mode(0o644), Kind::Submodule);
        assert_eq!(
            of("old.sh", Kind::of_mode(0o100_775)),
            Layout::Write(Kind::Executable)
        );
        assert_eq!(of("odd", Kind::of_mode(0o644)), Layout::EmptyDirectory);
    }

    #[test]
    fn a_link_breaking_the_target_rule_is_held_back_and_one_keeping_it_is_written() {
        assert_eq!(
            lay_out(&parts("lib/out"), Kind::Link, Some(b"../../etc")),
            Layout::HoldBack(HeldBack::Link(TargetError::Escapes))
        );
        assert_eq!(
            lay_out(&parts("lib/out"), Kind::Link, Some(b"/etc")),
            Layout::HoldBack(HeldBack::Link(TargetError::Absolute))
        );
        assert_eq!(
            lay_out(&parts("lib/data"), Kind::Link, Some(b"../data.txt")),
            Layout::Write(Kind::Link)
        );
        // A target not yet fetched is not judged.
        assert_eq!(
            lay_out(&parts("lib/out"), Kind::Link, None),
            Layout::Write(Kind::Link)
        );
    }

    #[test]
    fn gitmodules_is_laid_out_as_any_entry_of_its_kind() {
        assert_eq!(
            lay_out(&parts(".gitmodules"), Kind::Link, Some(b"other")),
            Layout::Write(Kind::Link)
        );
        assert_eq!(of(".gitmodules", Kind::Folder), Layout::Folder);
        assert_eq!(of(".gitmodules", Kind::File), Layout::Write(Kind::File));
    }

    #[test]
    fn gitattributes_is_laid_out_whatever_it_holds() {
        assert_eq!(of(".gitattributes", Kind::Folder), Layout::Folder);
        assert_eq!(of(".gitattributes", Kind::File), Layout::Write(Kind::File));
    }

    #[test]
    fn a_large_gitmodules_or_gitattributes_is_laid_out() {
        // Size is not the layout's to judge: only the path, the kind and a link's target are.
        assert_eq!(of("a/.gitmodules", Kind::File), Layout::Write(Kind::File));
        assert_eq!(
            of("a/.gitattributes", Kind::File),
            Layout::Write(Kind::File)
        );
    }

    #[test]
    fn a_submodule_is_an_empty_directory() {
        assert_eq!(of("vendor/lib", Kind::Submodule), Layout::EmptyDirectory);
    }

    #[test]
    fn an_empty_folder_is_not_laid_out_and_a_folder_holding_entries_is() {
        assert!(!folder_laid_out(true));
        assert!(folder_laid_out(false));
    }

    #[test]
    fn a_reason_to_hold_back_names_no_content() {
        assert_eq!(
            HeldBack::Link(TargetError::Escapes).to_string(),
            "a link's target climbs above the repository root"
        );
        assert!(HeldBack::Taken.to_string().contains("case"));
    }
}
