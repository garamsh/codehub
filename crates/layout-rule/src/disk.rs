//! The one question the layout rules leave to the filesystem (ADR 0112): whether it takes a name
//! for one it already holds. Of two names equal but for case or Unicode form the first is written,
//! and the later one is held back only where the filesystem folds them, which only the filesystem
//! can say.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Whether the filesystem under `root` takes `path`, relative to it, or a folder above it, for an
/// entry it already holds under another name: equal but for case or Unicode form, on a filesystem
/// that folds them. Such an entry is held back.
///
/// `known` says which paths, relative to `root`, the caller knows to stand there under their own
/// names, as those it wrote; they are not looked at again. A path that resolves and is not known
/// is told from a folded one by listing its folder, so a layout into an empty directory lists a
/// folder only where a name is folded.
///
/// # Errors
///
/// Where a path cannot be looked at or a folder listed.
pub fn taken(root: &Path, path: &Path, known: impl Fn(&Path) -> bool) -> io::Result<bool> {
    judge(
        path,
        known,
        |relative| match fs::symlink_metadata(root.join(relative)) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        },
        |folder, name| {
            for entry in fs::read_dir(root.join(folder))? {
                if entry?.file_name() == name {
                    return Ok(true);
                }
            }
            Ok(false)
        },
    )
}

/// [`taken`], over a filesystem `resolves` and `lists` stand for: whether a relative path resolves
/// to an entry, and whether a folder lists an entry of exactly a name.
fn judge(
    path: &Path,
    known: impl Fn(&Path) -> bool,
    resolves: impl Fn(&Path) -> io::Result<bool>,
    lists: impl Fn(&Path, &OsStr) -> io::Result<bool>,
) -> io::Result<bool> {
    let mut relative = PathBuf::new();
    for part in path.components() {
        let folder = relative.clone();
        relative.push(part);
        if known(&relative) {
            continue;
        }
        if !resolves(&relative)? {
            return Ok(false);
        }
        if !lists(&folder, part.as_os_str())? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT: AtomicU32 = AtomicU32::new(0);

    fn scratch() -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "layout-rule-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    /// A filesystem that folds case, holding `held` under the names given.
    fn folding(
        held: &[&str],
    ) -> (
        impl Fn(&Path) -> io::Result<bool>,
        impl Fn(&Path, &OsStr) -> io::Result<bool>,
    ) {
        let lower: Vec<String> = held.iter().map(|path| path.to_lowercase()).collect();
        let exact: Vec<String> = held.iter().map(|path| (*path).to_owned()).collect();
        let resolves = move |path: &Path| {
            let wanted = path.to_string_lossy().to_lowercase();
            Ok(lower.contains(&wanted))
        };
        let lists = move |folder: &Path, name: &OsStr| {
            let wanted = folder.join(name);
            Ok(exact.iter().any(|held| Path::new(held) == wanted))
        };
        (resolves, lists)
    }

    #[test]
    fn a_name_a_folding_filesystem_takes_for_one_it_holds_is_taken() {
        let (resolves, lists) = folding(&["README", "src", "src/Main.rs"]);
        assert!(judge(Path::new("readme"), |_| false, &resolves, &lists).unwrap());
        assert!(judge(Path::new("SRC/x.rs"), |_| false, &resolves, &lists).unwrap());
        assert!(judge(Path::new("src/main.rs"), |_| false, &resolves, &lists).unwrap());
        // The names as held, and a name it does not hold in any case, are not taken.
        assert!(!judge(Path::new("README"), |_| false, &resolves, &lists).unwrap());
        assert!(!judge(Path::new("src/Main.rs"), |_| false, &resolves, &lists).unwrap());
        assert!(!judge(Path::new("src/other.rs"), |_| false, &resolves, &lists).unwrap());
    }

    #[test]
    fn a_path_known_is_not_looked_at() {
        let (resolves, lists) = folding(&["src", "src/a"]);
        let looked = Cell::new(0);
        let counted = |path: &Path| {
            looked.set(looked.get() + 1);
            resolves(path)
        };
        let known = |path: &Path| path == Path::new("src");
        assert!(!judge(Path::new("src/a"), known, counted, &lists).unwrap());
        assert_eq!(looked.get(), 1, "only `src/a` is looked at");
    }

    #[test]
    fn on_disk_a_path_not_there_or_there_under_its_own_name_is_not_taken() {
        let root = scratch();
        assert!(!taken(&root, Path::new("a/b"), |_| false).unwrap());
        fs::create_dir_all(root.join("a")).unwrap();
        fs::write(root.join("a/b"), "x").unwrap();
        assert!(!taken(&root, Path::new("a/b"), |_| false).unwrap());
        fs::remove_dir_all(root).unwrap();
    }
}
