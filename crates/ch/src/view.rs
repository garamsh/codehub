//! A view: a directory that holds one workspace's files and keeps its own state in `.ch/`
//! (ADR 0048).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use chunking::{ChunkList, WHOLE_FILE_MAX};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use layout_rule::disk::{self, Names};
use layout_rule::entry::{self, HeldBack, Layout};
use serde::{Deserialize, Serialize};

use crate::command::address;
use crate::content::{Identity, identify_file};
use crate::failure::Failure;
use crate::state::RepositoryRef;
use crate::wire::{Kind, SnapshotChange};

/// The directory a view keeps its state in, at its root; never snapshotted.
const STATE_DIRECTORY: &str = ".ch";
const STATE_FILE: &str = "view.json";
/// The chunk lists of content the server holds, by address.
const LISTS_DIRECTORY: &str = "lists";
/// The repository's ignore rules, in gitignore syntax.
const IGNORE_FILE: &str = ".codehub/ignore";

/// What a file held: its kind and the address of its bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The kind of the file.
    pub kind: Kind,
    /// The address of its bytes, or of its chunk list.
    pub content: String,
    /// Whether it is stored as chunks.
    #[serde(default)]
    pub chunked: bool,
}

/// Whether the view's workspace is still there to change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// The workspace is open.
    Open,
    /// The view's workspace was landed or discarded from it.
    Closed,
}

/// The filesystem a view lies on, as [`View::held_back`] asks it of names and as a file of the
/// view is removed by: the filesystem itself, or in a test one that folds names.
pub(crate) trait Filesystem: Names + fmt::Debug + Sync {
    /// Removes the file at `path`, a link at its end not followed.
    ///
    /// # Errors
    ///
    /// Where the file cannot be removed.
    fn remove_file(&self, path: &Path) -> io::Result<()>;
}

impl Filesystem for disk::Disk {
    fn remove_file(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }
}

/// The filesystem itself, which a view lies on but in a test.
pub(crate) fn on_disk() -> &'static dyn Filesystem {
    &disk::Disk
}

/// A view and the state it keeps.
#[derive(Debug, Serialize, Deserialize)]
pub struct View {
    /// The directory the view is in.
    #[serde(skip)]
    pub root: PathBuf,
    /// The repository of the workspace.
    pub repository: RepositoryRef,
    /// The workspace's draft name.
    pub draft: String,
    /// The instance of the workspace the view was opened on.
    pub instance: u64,
    /// The changeset the workspace is based on; absent where `main` was unset.
    pub base: Option<String>,
    /// The directory of the repository the view covers; empty for all of it.
    pub prefix: String,
    /// Whether the workspace is open.
    pub phase: Phase,
    /// The base's files under the prefix.
    pub base_files: BTreeMap<String, Entry>,
    /// What each path held at the last snapshot.
    pub recorded: BTreeMap<String, Entry>,
    /// The filesystem the view lies on.
    #[serde(skip, default = "on_disk")]
    pub(crate) filesystem: &'static dyn Filesystem,
}

/// What a snapshot sends, and what the view then records.
#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    /// The changes since the last snapshot.
    pub changes: Vec<SnapshotChange>,
    /// What each path holds once they are recorded.
    pub recorded: BTreeMap<String, Entry>,
}

/// The ignore rules of a view's `.codehub/ignore`.
pub struct Rules(Gitignore);

impl Rules {
    /// The rules as the file stands in `root`; none where it does not exist.
    ///
    /// # Errors
    ///
    /// Fails where the file cannot be read or holds a rule that does not parse.
    pub fn read(root: &Path) -> Result<Self, Failure> {
        let file = root.join(IGNORE_FILE);
        if !file.is_file() {
            return Ok(Self(Gitignore::empty()));
        }
        let mut builder = GitignoreBuilder::new(root);
        if let Some(error) = builder.add(&file) {
            return Err(Failure::Other(format!("{IGNORE_FILE}: {error}")));
        }
        let rules = builder
            .build()
            .map_err(|error| Failure::Other(format!("{IGNORE_FILE}: {error}")))?;
        Ok(Self(rules))
    }

    /// Whether a rule matches `path`, relative to the view's root, or a directory above it.
    #[must_use]
    pub fn matches(&self, path: &Path, directory: bool) -> bool {
        self.0
            .matched_path_or_any_parents(path, directory)
            .is_ignore()
    }
}

fn outside_a_view() -> Failure {
    Failure::Usage("not in a view; run `ch open <directory>` to open one".to_owned())
}

fn closed_view() -> Failure {
    Failure::Usage(
        "this view is closed, its workspace landed or was discarded; run `ch open <directory>` to open a new one"
            .to_owned(),
    )
}

/// The path in a view at `root` of the repository path `path`.
///
/// # Errors
///
/// Fails where `path` is empty, climbs out of the root or names the state directory.
pub fn file_path(root: &Path, path: &str) -> Result<PathBuf, Failure> {
    let relative = Path::new(path);
    let plain = !path.is_empty()
        && relative
            .components()
            .all(|component| matches!(component, Component::Normal(_)));
    if !plain || relative.starts_with(STATE_DIRECTORY) {
        return Err(Failure::Other(format!(
            "{path:?} is not a path a view can hold"
        )));
    }
    Ok(root.join(relative))
}

/// The kind of the file `metadata`, read without following a link, describes.
fn kind_of(metadata: &fs::Metadata) -> Kind {
    if metadata.file_type().is_symlink() {
        Kind::Symlink
    } else if metadata.permissions().mode() & 0o111 == 0 {
        Kind::Regular
    } else {
        Kind::Executable
    }
}

/// The target of the symbolic link at `full`, as bytes.
///
/// # Errors
///
/// Fails where `full` is not a link or cannot be read.
pub(crate) fn link_bytes(full: &Path) -> Result<Vec<u8>, Failure> {
    fs::read_link(full)
        .map(|target| target.into_os_string().into_vec())
        .map_err(|error| failure(full, &error))
}

/// Whether the layout rules hold back what stands at `relative` for its name or its path (ADR
/// 0112), as `.git`: a snapshot never looks at such a place, so that what the user put there is
/// never sent, nor written over or removed by what the server holds there.
fn held_for_its_name(relative: &Path) -> bool {
    let parts: Vec<&[u8]> = relative
        .components()
        .map(|part| part.as_os_str().as_bytes())
        .collect();
    matches!(
        entry::lay_out(&parts, entry::Kind::Folder, None),
        Layout::HoldBack(_)
    )
}

/// The parts of the repository path `path`, for the layout rules.
pub(crate) fn parts(path: &str) -> Vec<&[u8]> {
    path.split('/').map(str::as_bytes).collect()
}

/// Lays out at `target`, the view's `path`, a symbolic link to `bytes`, by way of `staging` on the
/// same file system, so that what stood at `target` is replaced whole and never followed. A target
/// that breaks the rule (ADR 0107) is held back, and why is returned: it could lead out of the
/// view.
///
/// # Errors
///
/// Fails where the link cannot be made.
pub(crate) fn link(
    target: &Path,
    path: &str,
    bytes: &[u8],
    staging: &Path,
) -> Result<Option<HeldBack>, Failure> {
    if let Layout::HoldBack(why) = entry::lay_out(&parts(path), entry::Kind::Link, Some(bytes)) {
        return Ok(Some(why));
    }
    if let Some(parent) = staging.parent() {
        fs::create_dir_all(parent).map_err(|error| failure(parent, &error))?;
    }
    match fs::remove_file(staging) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(failure(staging, &error)),
    }
    std::os::unix::fs::symlink(OsStr::from_bytes(bytes), staging)
        .map_err(|error| failure(staging, &error))?;
    fs::rename(staging, target).map_err(|error| {
        // The failure to report is the rename's.
        let _ = fs::remove_file(staging);
        failure(target, &error)
    })?;
    Ok(None)
}

/// Writes `bytes` at `path` of the view at `root` as a file of `kind`: a file with the mode it
/// says, or a link to `bytes`.
///
/// # Errors
///
/// Fails where the path is not one a view holds, the layout rules hold it back (ADR 0112) or the
/// file cannot be written.
pub fn write_file(root: &Path, path: &str, kind: Kind, bytes: &[u8]) -> Result<(), Failure> {
    let target = target_path(root, path)?;
    if kind == Kind::Symlink {
        let staging = root.join(STATE_DIRECTORY).join("link");
        return match link(&target, path, bytes, &staging)? {
            Some(why) => Err(Failure::Other(format!("{path} was not laid out: {why}"))),
            None => Ok(()),
        };
    }
    fs::write(&target, bytes).map_err(|error| failure(&target, &error))?;
    set_mode(&target, kind)
}

/// [`file_path`], with the directories above the file created. No directory above it may be a
/// symbolic link: a link the view holds, or one put in a directory's place, would lead the write
/// to wherever it points.
///
/// # Errors
///
/// Fails where the path is not one a view holds, a directory above it is a link, or a directory
/// cannot be created.
pub fn target_path(root: &Path, path: &str) -> Result<PathBuf, Failure> {
    let target = file_path(root, path)?;
    let parts: Vec<Component<'_>> = Path::new(path).components().collect();
    let mut at = root.to_path_buf();
    for part in parts.split_last().map_or(&[][..], |(_, above)| above) {
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(Failure::Other(format!(
                    "{}: a directory above {path} is a symbolic link",
                    at.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(failure(&at, &error)),
        }
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|error| failure(parent, &error))?;
    }
    Ok(target)
}

/// Gives the file at `target` the mode `kind` says. A link has no mode of its own, and setting one
/// would follow it, so a link is left as it is.
///
/// # Errors
///
/// Fails where the mode cannot be set.
pub fn set_mode(target: &Path, kind: Kind) -> Result<(), Failure> {
    let mode = match kind {
        Kind::Regular => 0o644,
        Kind::Executable => 0o755,
        Kind::Symlink => return Ok(()),
    };
    fs::set_permissions(target, fs::Permissions::from_mode(mode))
        .map_err(|error| failure(target, &error))
}

fn failure(path: &Path, error: &io::Error) -> Failure {
    Failure::Other(format!("{}: {error}", path.display()))
}

impl View {
    /// The view that holds `start` or a directory above it, if any.
    ///
    /// # Errors
    ///
    /// Fails where a view's state cannot be read or does not parse.
    pub fn find(start: &Path) -> Result<Option<Self>, Failure> {
        for root in start.ancestors() {
            let file = root.join(STATE_DIRECTORY).join(STATE_FILE);
            let text = match fs::read_to_string(&file) {
                Ok(text) => text,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(failure(&file, &error)),
            };
            let mut view: Self = serde_json::from_str(&text)
                .map_err(|error| Failure::Other(format!("{}: {error}", file.display())))?;
            root.clone_into(&mut view.root);
            return Ok(Some(view));
        }
        Ok(None)
    }

    /// The open view that holds `start` or a directory above it.
    ///
    /// # Errors
    ///
    /// Fails as a usage error where there is no view or it is closed, and otherwise as
    /// [`View::find`] does.
    pub fn find_open(start: &Path) -> Result<Self, Failure> {
        Self::find(start)?.ok_or_else(outside_a_view)?.ensure_open()
    }

    /// The version of `held`, the instance and version the server holds, where the instance is the
    /// view's. Otherwise the view is refused: its
    /// workspace has closed without the view, by expiry or by a landing or discard elsewhere.
    ///
    /// # Errors
    ///
    /// Fails as a usage error where the server holds no workspace or another instance.
    pub fn version_of(&self, held: Option<(u64, u64)>) -> Result<u64, Failure> {
        match held {
            Some((instance, version)) if instance == self.instance => Ok(version),
            Some(_) | None => Err(Failure::Usage(
                "this view's workspace has expired or was closed elsewhere; run `ch open <directory>` to open a new one"
                    .to_owned(),
            )),
        }
    }

    /// The view itself where its workspace is open.
    ///
    /// # Errors
    ///
    /// Fails as a usage error where the view is closed.
    pub fn ensure_open(self) -> Result<Self, Failure> {
        match self.phase {
            Phase::Open => Ok(self),
            Phase::Closed => Err(closed_view()),
        }
    }

    /// Writes the state, which replaces the earlier one whole or not at all.
    ///
    /// # Errors
    ///
    /// Fails where the state cannot be written.
    pub fn save(&self) -> Result<(), Failure> {
        let directory = self.root.join(STATE_DIRECTORY);
        fs::create_dir_all(&directory).map_err(|error| failure(&directory, &error))?;
        let text = serde_json::to_string(self)
            .map_err(|error| Failure::Other(format!("cannot write the view's state: {error}")))?;
        let temporary = directory.join(format!("{STATE_FILE}.tmp"));
        fs::write(&temporary, text).map_err(|error| failure(&temporary, &error))?;
        let file = directory.join(STATE_FILE);
        fs::rename(&temporary, &file).map_err(|error| failure(&file, &error))
    }

    /// Where a download is written before it takes the place of a file of the view.
    pub(crate) fn staging(&self) -> PathBuf {
        self.root.join(STATE_DIRECTORY).join("download")
    }

    /// Keeps the chunk list of content the server holds, so that a later snapshot of the same
    /// path uploads only the chunks that differ.
    pub(crate) fn keep_list(&self, identity: &Identity) -> Result<(), Failure> {
        let Some(list) = &identity.list else {
            return Ok(());
        };
        let target = self.list_file(&identity.content);
        let directory = self.root.join(STATE_DIRECTORY).join(LISTS_DIRECTORY);
        fs::create_dir_all(&directory).map_err(|error| failure(&directory, &error))?;
        fs::write(&target, list.encode()).map_err(|error| failure(&target, &error))
    }

    fn list_file(&self, content: &str) -> PathBuf {
        self.root
            .join(STATE_DIRECTORY)
            .join(LISTS_DIRECTORY)
            .join(content.trim_start_matches("sha256:"))
    }

    /// The chunks the server keeps for `path`: those of the base's file and of the last
    /// snapshot's, as far as their lists are kept here. A list that is missing or unreadable
    /// costs an upload and nothing else.
    pub(crate) fn held_chunks(&self, path: &str) -> BTreeSet<[u8; 32]> {
        [self.base_files.get(path), self.recorded.get(path)]
            .into_iter()
            .flatten()
            .filter(|entry| entry.chunked)
            .filter_map(|entry| fs::read(self.list_file(&entry.content)).ok())
            .filter_map(|bytes| ChunkList::decode(&bytes).ok())
            .flat_map(|list| list.chunks().to_vec())
            .map(|chunk| chunk.digest)
            .collect()
    }

    /// Whether `path`, relative to the root, is the prefix or lies under it.
    #[must_use]
    pub fn covers(&self, path: &Path) -> bool {
        path.starts_with(&self.prefix)
    }

    /// Whether the snapshot tracks `path`: a rule does not match it, or the base holds it.
    fn tracks(&self, rules: &Rules, path: &str) -> bool {
        self.base_files.contains_key(path) || !rules.matches(Path::new(path), false)
    }

    /// Whether the base holds a file under the directory `path`.
    fn base_holds_under(&self, path: &Path) -> bool {
        let Some(directory) = path.to_str() else {
            return false;
        };
        let start = format!("{directory}/");
        self.base_files
            .range(start.clone()..)
            .next()
            .is_some_and(|(held, _)| held.starts_with(&start))
    }

    /// Why the layout rules hold `path`, of `kind`, back (ADR 0112), judged before it is fetched:
    /// a path no filesystem should be given, one under a link that stands in a directory's place,
    /// or one the filesystem takes for a path the view already holds under another name. A link's
    /// target is judged once fetched ([`link`]).
    ///
    /// # Errors
    ///
    /// Fails where the view's files cannot be looked at.
    pub fn held_back(&self, path: &str, kind: Kind) -> Result<Option<HeldBack>, Failure> {
        let kind = match kind {
            Kind::Regular => entry::Kind::File,
            Kind::Executable => entry::Kind::Executable,
            Kind::Symlink => entry::Kind::Link,
        };
        if let Layout::HoldBack(why) = entry::lay_out(&parts(path), kind, None) {
            return Ok(Some(why));
        }
        let mut at = self.root.clone();
        let above: Vec<Component<'_>> = Path::new(path).components().collect();
        for part in above.split_last().map_or(&[][..], |(_, above)| above) {
            at.push(part);
            match fs::symlink_metadata(&at) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Ok(Some(HeldBack::ThroughALink));
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                Err(error) => return Err(failure(&at, &error)),
            }
        }
        let taken = disk::taken_on(self.filesystem, &self.root, Path::new(path), |relative| {
            self.knows(relative)
        })
        .map_err(|error| failure(&self.root.join(path), &error))?;
        Ok(taken.then_some(HeldBack::Taken))
    }

    /// Whether the view knows `relative` to stand on disk under its own name: a file it recorded,
    /// which it wrote or found there, or a directory above one. A file of the base is not known by
    /// that alone, since the base also holds the files held back.
    fn knows(&self, relative: &Path) -> bool {
        let Some(path) = relative.to_str() else {
            return false;
        };
        let start = format!("{path}/");
        self.recorded.contains_key(path)
            || self
                .recorded
                .range(start.clone()..)
                .next()
                .is_some_and(|(held, _)| held.starts_with(&start))
    }

    /// Removes the view's file at `full`, where there is one.
    ///
    /// # Errors
    ///
    /// Fails where the file is there and cannot be removed.
    pub(crate) fn remove_file(&self, full: &Path) -> Result<(), Failure> {
        match self.filesystem.remove_file(full) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(failure(full, &error)),
        }
    }

    /// What the view holds at `path` now: `None` where there is no such file.
    ///
    /// # Errors
    ///
    /// Fails where the path is not one a view holds, or the file cannot be read, or the path is
    /// something other than a file.
    pub fn held(&self, path: &str) -> Result<Option<Entry>, Failure> {
        let target = file_path(&self.root, path)?;
        let metadata = match fs::symlink_metadata(&target) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(failure(&target, &error)),
        };
        if !metadata.is_file() && !metadata.file_type().is_symlink() {
            return Err(Failure::Other(format!("{path} is not a file")));
        }
        self.entry(path, &target, &metadata).map(Some)
    }

    /// The entry of the file at `full`, the view's `path`, which `metadata` describes without
    /// following a link.
    fn entry(&self, path: &str, full: &Path, metadata: &fs::Metadata) -> Result<Entry, Failure> {
        let kind = kind_of(metadata);
        if kind == Kind::Symlink {
            return Ok(Entry {
                kind,
                content: address(&link_bytes(full)?),
                chunked: false,
            });
        }
        // A whole blob above 8 MiB from before chunking stays one while its bytes are unchanged.
        if metadata.len() > WHOLE_FILE_MAX {
            let whole = [self.recorded.get(path), self.base_files.get(path)]
                .into_iter()
                .flatten()
                .filter(|entry| !entry.chunked)
                .collect::<Vec<_>>();
            if !whole.is_empty() {
                let content = address(&fs::read(full).map_err(|error| failure(full, &error))?);
                if whole.iter().any(|entry| entry.content == content) {
                    return Ok(Entry {
                        kind,
                        content,
                        chunked: false,
                    });
                }
            }
        }
        let identity = identify_file(full)?;
        Ok(Entry {
            kind,
            chunked: identity.chunked(),
            content: identity.content,
        })
    }

    /// The files of the view that a snapshot tracks, by path.
    ///
    /// # Errors
    ///
    /// Fails where a directory or a file cannot be read, or a tracked file's name is not UTF-8.
    pub fn scan(&self, rules: &Rules) -> Result<BTreeMap<String, Entry>, Failure> {
        let mut found = BTreeMap::new();
        self.walk(rules, &self.root, Path::new(""), &mut found)?;
        Ok(found)
    }

    fn walk(
        &self,
        rules: &Rules,
        directory: &Path,
        relative: &Path,
        found: &mut BTreeMap<String, Entry>,
    ) -> Result<(), Failure> {
        let entries = fs::read_dir(directory).map_err(|error| failure(directory, &error))?;
        for entry in entries {
            let entry = entry.map_err(|error| failure(directory, &error))?;
            let name = entry.file_name();
            if relative.as_os_str().is_empty() && name == STATE_DIRECTORY {
                continue;
            }
            let below = relative.join(&name);
            if held_for_its_name(&below) {
                continue;
            }
            let full = entry.path();
            let file_type = entry.file_type().map_err(|error| failure(&full, &error))?;
            if file_type.is_dir() {
                // Another view's directory is not part of this one.
                if full.join(STATE_DIRECTORY).exists() {
                    continue;
                }
                let near =
                    below.starts_with(&self.prefix) || Path::new(&self.prefix).starts_with(&below);
                if near && (!rules.matches(&below, true) || self.base_holds_under(&below)) {
                    self.walk(rules, &full, &below, found)?;
                }
            } else if (file_type.is_file() || file_type.is_symlink()) && self.covers(&below) {
                let Some(path) = below.to_str() else {
                    if rules.matches(&below, false) {
                        continue;
                    }
                    return Err(Failure::Other(format!(
                        "{}: the name is not UTF-8",
                        full.display()
                    )));
                };
                if !self.tracks(rules, path) {
                    continue;
                }
                let metadata =
                    fs::symlink_metadata(&full).map_err(|error| failure(&full, &error))?;
                found.insert(path.to_owned(), self.entry(path, &full, &metadata)?);
            }
        }
        Ok(())
    }

    /// What a snapshot of the view as it now stands, `current`, sends and records.
    ///
    /// A path back at the base's content is sent as a restore, a path gone that the base lacks
    /// likewise, and one gone that the base holds as a deletion. A recorded path that a rule now
    /// ignores is no longer scanned, so it is gone and the base lacks it: a restore. A recorded
    /// path the layout rules hold back for its name, as a view opened before them recorded
    /// `.git/config`, is not scanned either and is no change: it is only no longer recorded.
    #[must_use]
    pub fn plan(&self, current: BTreeMap<String, Entry>) -> Plan {
        let mut changes = Vec::new();
        for (path, entry) in &current {
            if self.recorded.get(path) == Some(entry) {
                continue;
            }
            changes.push(if self.base_files.get(path) == Some(entry) {
                SnapshotChange::Restore { path: path.clone() }
            } else {
                SnapshotChange::File {
                    path: path.clone(),
                    kind: entry.kind,
                    chunked: entry.chunked,
                    content: entry.content.clone(),
                }
            });
        }
        let recorded = current;
        for path in self.recorded.keys() {
            if recorded.contains_key(path) || held_for_its_name(Path::new(path)) {
                continue;
            }
            changes.push(if self.base_files.contains_key(path) {
                SnapshotChange::Delete { path: path.clone() }
            } else {
                SnapshotChange::Restore { path: path.clone() }
            });
        }
        Plan { changes, recorded }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(content: &str) -> Entry {
        Entry {
            kind: Kind::Regular,
            content: content.to_owned(),
            chunked: false,
        }
    }

    fn view(base: &[(&str, &str)], recorded: &[(&str, &str)]) -> View {
        let map = |files: &[(&str, &str)]| {
            files
                .iter()
                .map(|(path, content)| ((*path).to_owned(), entry(content)))
                .collect()
        };
        View {
            root: PathBuf::new(),
            repository: "o/r".parse().unwrap(),
            draft: "default".to_owned(),
            instance: 0,
            base: None,
            prefix: String::new(),
            phase: Phase::Open,
            base_files: map(base),
            recorded: map(recorded),
            filesystem: on_disk(),
        }
    }

    fn rules(lines: &[&str]) -> Rules {
        let mut builder = GitignoreBuilder::new("");
        for line in lines {
            builder.add_line(None, line).unwrap();
        }
        Rules(builder.build().unwrap())
    }

    fn current(files: &[(&str, &str)]) -> BTreeMap<String, Entry> {
        files
            .iter()
            .map(|(path, content)| ((*path).to_owned(), entry(content)))
            .collect()
    }

    #[test]
    fn sends_a_file_back_at_its_base_content_as_a_restore() {
        let view = view(&[("a", "base")], &[("a", "edited")]);
        let plan = view.plan(current(&[("a", "base")]));
        assert_eq!(plan.changes, [SnapshotChange::Restore { path: "a".into() }]);
        assert_eq!(plan.recorded, current(&[("a", "base")]));
    }

    #[test]
    fn sends_a_removed_file_as_a_deletion_where_the_base_holds_it_and_as_a_restore_where_not() {
        let view = view(&[("a", "base")], &[("a", "base"), ("b", "new")]);
        let plan = view.plan(current(&[]));
        assert_eq!(
            plan.changes,
            [
                SnapshotChange::Delete { path: "a".into() },
                SnapshotChange::Restore { path: "b".into() }
            ]
        );
        assert!(plan.recorded.is_empty());
    }

    #[test]
    fn restores_a_recorded_path_a_rule_now_ignores_and_the_base_lacks() {
        let view = view(&[], &[("out/x", "one")]);
        let plan = view.plan(current(&[]));
        assert_eq!(
            plan.changes,
            [SnapshotChange::Restore {
                path: "out/x".into()
            }]
        );
        assert!(plan.recorded.is_empty());
    }

    #[test]
    fn tracks_an_ignored_path_only_where_the_base_holds_it() {
        let view = view(&[("out/kept", "base")], &[]);
        let rules = rules(&["out/"]);
        assert!(view.tracks(&rules, "out/kept"));
        assert!(!view.tracks(&rules, "out/other"));
    }

    #[test]
    fn scans_a_link_as_its_target_without_walking_into_the_directory_it_names() {
        let root = std::env::temp_dir().join(format!("ch-scan-link-{}", std::process::id()));
        fs::create_dir_all(root.join("d")).unwrap();
        fs::write(root.join("d/f"), "f").unwrap();
        std::os::unix::fs::symlink("d", root.join("l")).unwrap();
        let mut view = view(&[], &[]);
        view.root.clone_from(&root);

        let found = view.scan(&rules(&[])).unwrap();
        let kinds: Vec<_> = found
            .iter()
            .map(|(path, entry)| (path.as_str(), entry.kind, entry.content.clone()))
            .collect();
        assert_eq!(
            kinds,
            [
                ("d/f", Kind::Regular, address(b"f")),
                ("l", Kind::Symlink, address(b"d")),
            ]
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_view_that_recorded_a_place_now_held_back_for_its_name_sends_no_change_of_it() {
        let root = std::env::temp_dir().join(format!("ch-plan-git-{}", std::process::id()));
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".git/config"), "hooks").unwrap();
        // As a view opened before the layout rules recorded it, beside a file the user removed.
        let files = [(".git/config", "hooks"), ("gone", "base")];
        let mut view = view(&files, &files);
        view.root.clone_from(&root);

        let plan = view.plan(view.scan(&rules(&[])).unwrap());
        // The control: the removed file is still sent as a deletion.
        assert_eq!(
            plan.changes,
            [SnapshotChange::Delete {
                path: "gone".into()
            }]
        );
        assert!(plan.recorded.is_empty());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn refuses_a_path_that_climbs_out_of_the_view_or_names_its_state() {
        let root = Path::new("/v");
        assert!(file_path(root, "a/b").is_ok());
        for path in ["", "../a", "a/../b", "/a", ".ch/view.json"] {
            assert!(file_path(root, path).is_err(), "{path}");
        }
    }
}
