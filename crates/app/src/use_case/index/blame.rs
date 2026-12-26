//! A file's blame: derived on the first query that needs it, and stored per file-version node
//! (ADR 0081).

use std::collections::BTreeMap;

use crate::domain::index::blame::{self, Blame};
use crate::domain::index::file_version::{self, FileVersionNode};
use crate::domain::ledger::merge::is_text;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::path::Path;
use crate::port::driven::index::derived_data::DerivedData;
use crate::port::driven::ledger::changeset_log::ChangesetLog;
use crate::port::driven::store::object_store::ObjectStore;
use crate::port::driving::workspaces::source_control::{BlameError, BlameLine, FileBlame};
use crate::use_case::index::history::version_at;

/// The blame of the file at `path` as of the changeset `at`.
///
/// # Errors
///
/// [`BlameError::NotFound`] where `at` holds no file at `path`, and otherwise the failure of a
/// port or of deriving file-version nodes.
pub async fn file_blame(
    objects: &dyn ObjectStore,
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    at: Address,
    path: &Path,
) -> Result<FileBlame, BlameError> {
    let head = version_at(log, derived, repository, at, path)
        .await?
        .ok_or_else(|| BlameError::NotFound(path.clone()))?;
    let Some(blame) = blame_of(objects, derived, repository, head).await? else {
        return Ok(FileBlame::Binary);
    };

    let mut origins: BTreeMap<Address, BlameLine> = BTreeMap::new();
    let mut lines = Vec::new();
    for run in blame.runs() {
        let line = match origins.get(&run.origin) {
            Some(line) => line.clone(),
            None => {
                let node = derived.file_version_node(repository, run.origin).await?;
                let changeset = log.get(repository, node.changeset).await?;
                let line = BlameLine {
                    changeset: node.changeset,
                    author: changeset.author,
                    timestamp: changeset.timestamp,
                };
                origins.insert(run.origin, line.clone());
                line
            }
        };
        lines.extend((0..run.lines).map(|_| line.clone()));
    }
    Ok(FileBlame::Lines(lines))
}

/// The blame of the node `head`, `None` where its content is not text.
///
/// A stored blame is read. Otherwise the blame of `head` and of each version it reaches that has
/// none stored is computed, oldest first, and each is stored as it is computed.
async fn blame_of(
    objects: &dyn ObjectStore,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    head: Address,
) -> Result<Option<Blame>, BlameError> {
    if let Some(stored) = derived.blame(repository, head).await? {
        return Ok(Some(stored));
    }
    let node = derived.file_version_node(repository, head).await?;
    // A chunked file is binary, and its content address names a list, not the file's bytes.
    if node.file.chunked {
        return Ok(None);
    }
    let content = objects.get(repository, node.file.content).await?;
    // A binary file stores nothing, so it is answered before its history is walked.
    if !is_text(&content) {
        return Ok(None);
    }

    // The versions to compute, and the stored blames the walk stops at.
    let mut missing: BTreeMap<Address, FileVersionNode> = BTreeMap::new();
    let mut blames: BTreeMap<Address, Blame> = BTreeMap::new();
    let mut files: BTreeMap<Address, Address> = BTreeMap::new();
    let mut pending = node.previous.clone();
    files.insert(head, node.file.content);
    missing.insert(head, node);
    while let Some(address) = pending.pop() {
        if files.contains_key(&address) {
            continue;
        }
        let node = derived.file_version_node(repository, address).await?;
        files.insert(address, node.file.content);
        match derived.blame(repository, address).await? {
            Some(stored) => {
                blames.insert(address, stored);
            }
            None => {
                pending.extend(node.previous.iter().copied());
                missing.insert(address, node);
            }
        }
    }

    // How many diffs still need each version's content, which is held until the last of them.
    let mut uses: BTreeMap<Address, usize> = BTreeMap::new();
    for previous in missing.values().flat_map(|node| &node.previous) {
        *uses.entry(*previous).or_default() += 1;
    }
    let mut held = BTreeMap::from([(head, content)]);
    // Only the order along previous lists matters here, so timestamps are left equal.
    let order = file_version::newest_first(&missing, |_| 0);
    for address in order.into_iter().rev() {
        let Some(node) = missing.get(&address) else {
            continue;
        };
        for previous in &node.previous {
            if let (true, false, Some(file)) = (
                blames.contains_key(previous),
                held.contains_key(previous),
                files.get(previous),
            ) {
                held.insert(*previous, objects.get(repository, *file).await?);
            }
        }
        let content = match held.remove(&address) {
            Some(content) => content,
            None => objects.get(repository, node.file.content).await?,
        };
        let previous: Vec<blame::Previous<'_>> = node
            .previous
            .iter()
            .map(|previous| Some((held.get(previous)?.as_slice(), blames.get(previous)?)))
            .collect();
        if let Some(computed) = blame::blame(address, &content, &previous) {
            derived
                .put_blame(repository, address, computed.clone())
                .await?;
            blames.insert(address, computed);
        }
        for previous in &node.previous {
            if let Some(left) = uses.get_mut(previous) {
                *left = left.saturating_sub(1);
                if *left == 0 {
                    held.remove(previous);
                }
            }
        }
        if uses.get(&address).is_some_and(|left| *left > 0) {
            held.insert(address, content);
        }
    }
    Ok(blames.remove(&head))
}
