//! A path's history: its file-version nodes, derived on the first query that needs them
//! (ADR 0011), listed through merges in ADR 0081's order.

use std::collections::BTreeMap;

use crate::domain::index::file_version::{self, FileVersions};
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::derivation;
use crate::domain::store::path::Path;
use crate::port::driven::index::derived_data::{DerivedData, DerivedDataError};
use crate::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use crate::port::driving::workspaces::source_control::{HistoryError, Version, Walk};

/// The versions of `path` as of the changeset `at`, or as of `main` where `at` is `None`, newest
/// first, following the previous versions `walk` names; none where `main` is unset.
///
/// Derives and stores the file-version nodes of `at` and of each ancestor that lacks them, and reads
/// each version's author, timestamp and message from its changeset.
///
/// # Errors
///
/// The failure of a port, or [`HistoryError::FileVersions`] where a changeset's nodes cannot be
/// derived.
pub async fn history(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    at: Option<Address>,
    path: &Path,
    walk: Walk,
) -> Result<Vec<Version>, HistoryError> {
    let at = match at {
        Some(at) => at,
        None => match log.read_ref(repository, Ref::Main).await? {
            Some(main) => main,
            None => return Ok(Vec::new()),
        },
    };
    let head = version_at(log, derived, repository, at, path).await?;

    let mut nodes = BTreeMap::new();
    // The author, timestamp and message of each node's changeset.
    let mut changesets = BTreeMap::new();
    let mut pending: Vec<Address> = head.into_iter().collect();
    while let Some(address) = pending.pop() {
        if nodes.contains_key(&address) {
            continue;
        }
        let node = derived.file_version_node(repository, address).await?;
        let changeset = log.get(repository, node.changeset).await?;
        changesets.insert(node.changeset, changeset);
        match walk {
            Walk::Every => pending.extend(node.previous.iter().copied()),
            Walk::FirstPrevious => pending.extend(node.previous.first()),
        }
        nodes.insert(address, node);
    }

    let order = file_version::newest_first(&nodes, |changeset| {
        changesets
            .get(&changeset)
            .map_or(0, |changeset| changeset.timestamp)
    });
    Ok(order
        .into_iter()
        .filter_map(|address| nodes.remove(&address))
        .filter_map(|node| {
            let changeset = changesets.get(&node.changeset)?;
            Some(Version {
                changeset: node.changeset,
                author: changeset.author.clone(),
                timestamp: changeset.timestamp,
                message: changeset.message.clone(),
                path: node.path,
                file: node.file,
                previous: node.previous,
            })
        })
        .collect())
}

/// The file-version node of `path` as of the changeset `at`, if `at` holds the path, after
/// deriving the nodes of `at` and of each ancestor that lacks them.
///
/// # Errors
///
/// As [`history`].
pub(crate) async fn version_at(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    at: Address,
    path: &Path,
) -> Result<Option<Address>, HistoryError> {
    derive_file_versions(log, derived, repository, at).await?;
    let mut value = derived
        .file_versions(repository, at)
        .await?
        .ok_or(DerivedDataError::NotFound(at))?;
    Ok(value.remove(path))
}

/// Derives the file-version nodes of `at`, after those of each ancestor that lacks them.
async fn derive_file_versions(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    at: Address,
) -> Result<(), HistoryError> {
    let mut pending = vec![at];
    while let Some(id) = pending.pop() {
        if derived.file_versions(repository, id).await?.is_some() {
            continue;
        }
        let changeset = log.get(repository, id).await?;
        let mut values = Vec::with_capacity(changeset.parents.len());
        let mut underived = Vec::new();
        for parent in &changeset.parents {
            match derived.file_versions(repository, *parent).await? {
                Some(value) => values.push(value),
                None => underived.push(*parent),
            }
        }
        if underived.is_empty() {
            let step = derivation::derive(&FileVersions, &changeset, &values)?;
            derived
                .put_file_versions(repository, id, step.value, step.objects)
                .await?;
        } else {
            // Revisited once its parents are derived.
            pending.push(id);
            pending.extend(underived);
        }
    }
    Ok(())
}
