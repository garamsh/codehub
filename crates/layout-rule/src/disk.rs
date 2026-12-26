//! The one question the layout rules leave to the filesystem (ADR 0112): whether it takes a name
//! for one it already holds. Of two names equal but for case or Unicode form the first is written,
//! and the later one is held back only where the filesystem folds them, which only the filesystem
//! can say.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The two questions [`taken`] asks of a filesystem, so that a caller can ask them of another one,
/// as a test asks them of one that folds names.
pub trait Names {
    /// Whether `path` resolves to an entry, a link at its end not followed. A path with a file in
    /// a folder's place above it resolves to none.
    ///
    /// # Errors
    ///
    /// Where the path cannot be looked at.
    fn resolves(&self, path: &Path) -> io::Result<bool>;

    /// Whether the folder `folder` lists an entry of exactly the name `name`.
    ///
    /// # Errors
    ///
    /// Where the folder cannot be listed.
    fn lists(&self, folder: &Path, name: &OsStr) -> io::Result<bool>;
}

/// The filesystem itself.
#[derive(Clone, Copy, Debug, Default)]
pub struct Disk;

impl Names for Disk {
    fn resolves(&self, path: &Path) -> io::Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    fn lists(&self, folder: &Path, name: &OsStr) -> io::Result<bool> {
        for entry in fs::read_dir(folder)? {
            if entry?.file_name() == name {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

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
    taken_on(&Disk, root, path, known)
}

/// [`taken`], asked of the filesystem `names`.
///
/// # Errors
///
/// Where `names` cannot answer.
pub fn taken_on(
    names: &(impl Names + ?Sized),
    root: &Path,
    path: &Path,
    known: impl Fn(&Path) -> bool,
) -> io::Result<bool> {
    let mut relative = PathBuf::new();
    for part in path.components() {
        let folder = root.join(&relative);
        relative.push(part);
        if known(&relative) {
            continue;
        }
        if !names.resolves(&root.join(&relative))? {
            return Ok(false);
        }
        if !names.lists(&folder, part.as_os_str())? {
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
    struct Folding(Vec<String>);

    impl Folding {
        fn new(held: &[&str]) -> Self {
            Self(held.iter().map(|path| (*path).to_owned()).collect())
        }
    }

    impl Names for Folding {
        fn resolves(&self, path: &Path) -> io::Result<bool> {
            let wanted = path.to_string_lossy().to_lowercase();
            Ok(self.0.iter().any(|held| held.to_lowercase() == wanted))
        }

        fn lists(&self, folder: &Path, name: &OsStr) -> io::Result<bool> {
            let wanted = folder.join(name);
            Ok(self.0.iter().any(|held| Path::new(held) == wanted))
        }
    }

    /// Counts the paths it is asked to resolve.
    struct Counted<'a>(&'a Folding, Cell<u32>);

    impl Names for Counted<'_> {
        fn resolves(&self, path: &Path) -> io::Result<bool> {
            self.1.set(self.1.get() + 1);
            self.0.resolves(path)
        }

        fn lists(&self, folder: &Path, name: &OsStr) -> io::Result<bool> {
            self.0.lists(folder, name)
        }
    }

    #[test]
    fn a_name_a_folding_filesystem_takes_for_one_it_holds_is_taken() {
        let folding = Folding::new(&["README", "src", "src/Main.rs"]);
        let taken = |path: &str| taken_on(&folding, Path::new(""), Path::new(path), |_| false);
        assert!(taken("readme").unwrap());
        assert!(taken("SRC/x.rs").unwrap());
        assert!(taken("src/main.rs").unwrap());
        // The names as held, and a name it does not hold in any case, are not taken.
        assert!(!taken("README").unwrap());
        assert!(!taken("src/Main.rs").unwrap());
        assert!(!taken("src/other.rs").unwrap());
    }

    #[test]
    fn a_path_known_is_not_looked_at() {
        let folding = Folding::new(&["src", "src/a"]);
        let counted = Counted(&folding, Cell::new(0));
        let known = |path: &Path| path == Path::new("src");
        assert!(!taken_on(&counted, Path::new(""), Path::new("src/a"), known).unwrap());
        assert_eq!(counted.1.get(), 1, "only `src/a` is looked at");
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

    #[test]
    fn on_disk_a_path_under_a_file_in_a_folders_place_resolves_to_nothing_and_is_not_taken() {
        let root = scratch();
        fs::write(root.join(".git"), "").unwrap();
        assert!(!Disk.resolves(&root.join(".git/config")).unwrap());
        assert!(!taken(&root, Path::new(".git/config"), |_| false).unwrap());
        fs::remove_dir_all(root).unwrap();
    }
}
