//! Moving a cache ref: forward along `main`, to the tree a passing run left in its cache path
//! (ADR 0049); and the cache refs of a workspace instance: seeded from `main`'s, moved after a run
//! and removed when the instance closes (ADR 0051). A cache ref is kept under its check and the
//! check's scope (ADR 0112).

use std::collections::BTreeMap;

use crate::domain::checks::job::{CacheKey, CacheRef, empty_output_tree};
use crate::domain::organisation::name::CheckName;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::path::{Path, Prefix};
use crate::domain::workspaces::draft::Instance;
use crate::port::driven::checks::cache_refs::{CacheRefs, CacheRefsError};
use crate::port::driven::index::derived_data::{DerivedData, DerivedDataError};
use crate::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError};
use crate::use_case::checks::first_parent::advance_forward;
use crate::use_case::index::ancestry::first_parent_depth;

/// The driven ports a cache ref advance is made over.
pub(crate) struct AdvancePorts<'a> {
    pub refs: &'a dyn CacheRefs,
    pub log: &'a dyn ChangesetLog,
    pub derived: &'a dyn DerivedData,
}

/// Points the cache ref kept under `key` in `repository` at `tree`, as left by `changeset` of a
/// check that declares `declared`, unless it records `changeset` or a descendant of it, following
/// first parents, whatever it declares: a job of an older definition that ends late does not
/// replace the ref of a newer one. Where the ref moves between the read and the compare-and-swap,
/// decides again over where it moved.
///
/// # Errors
///
/// The failure of the cache refs, of the changeset log or of derived data.
pub(crate) async fn advance<E>(
    ports: AdvancePorts<'_>,
    repository: RepositoryId,
    key: &CacheKey,
    changeset: Address,
    tree: Address,
    declared: Address,
) -> Result<(), E>
where
    E: From<CacheRefsError> + From<ChangesetLogError> + From<DerivedDataError>,
{
    let AdvancePorts { refs, log, derived } = ports;
    advance_forward(
        log,
        derived,
        repository,
        changeset,
        || async {
            let current = refs.cache_ref(repository, key).await?;
            Ok::<_, E>(current.map(|current| current.changeset))
        },
        |current| async move {
            Ok::<_, E>(
                refs.advance_cache_ref(
                    repository,
                    key,
                    current,
                    CacheRef {
                        tree,
                        changeset,
                        declared,
                    },
                )
                .await?,
            )
        },
    )
    .await
}

/// The driven ports a workspace's cache ref is seeded over.
pub struct SeedPorts<'a> {
    /// Holds the cache refs.
    pub refs: &'a dyn CacheRefs,
    /// Holds the changesets, whose order on `main` picks the seed.
    pub log: &'a dyn ChangesetLog,
    /// Holds the first-parent entries of the changesets.
    pub derived: &'a dyn DerivedData,
}

/// `main`'s cache ref of `path`, which a workspace run seeds its own from (ADR 0112): of the cache
/// refs of `path` that checks of the whole repository's folder keep, under any scope, those that
/// `declared` holds the check's digest of, the one whose changeset is latest on `main`, and of
/// those the one with the smallest key, which leads with the check's name. `None` where no such
/// check keeps one. `declared` is, for each check of the folder as `main` defines it, its
/// [`CheckDefinition::declared_digest`], so that a ref an older definition left counts as absent.
///
/// [`CheckDefinition::declared_digest`]: crate::domain::checks::check::CheckDefinition::declared_digest
///
/// # Errors
///
/// The failure of the cache refs, of the changeset log or of derived data.
pub async fn main_cache_ref<E>(
    ports: &SeedPorts<'_>,
    repository: RepositoryId,
    path: &Path,
    declared: &BTreeMap<CheckName, Address>,
) -> Result<Option<CacheRef>, E>
where
    E: From<CacheRefsError> + From<ChangesetLogError> + From<DerivedDataError>,
{
    let mut held = ports
        .refs
        .folder_cache_refs(repository, &Prefix::whole(), path)
        .await?
        .into_iter()
        .filter(|(key, cache)| declared.get(&key.check.name) == Some(&cache.declared));
    let Some((_, mut latest)) = held.next() else {
        return Ok(None);
    };
    // The refs come in the order of their keys, so a later ref replaces the latest only where its
    // changeset is later.
    let mut depth = None;
    for (_, candidate) in held {
        if candidate.changeset == latest.changeset {
            continue;
        }
        let latest_depth = match depth {
            Some(known) => known,
            None => {
                first_parent_depth::<E>(ports.log, ports.derived, repository, latest.changeset)
                    .await?
            }
        };
        let candidate_depth =
            first_parent_depth::<E>(ports.log, ports.derived, repository, candidate.changeset)
                .await?;
        if candidate_depth > latest_depth {
            latest = candidate;
            depth = Some(candidate_depth);
        } else {
            depth = Some(latest_depth);
        }
    }
    Ok(Some(latest))
}

/// The tree of the workspace cache ref of `path` of `instance` in `repository`, which a run
/// starts from. Where the instance has no ref for `path`, creates it from `main`'s
/// ([`main_cache_ref`], of the checks `declared` holds), or empty where `main` has none. Where the ref is created between the read
/// and the create, returns the tree that was created.
///
/// # Errors
///
/// The failure of the cache refs, of the changeset log or of derived data.
pub async fn seed_workspace_cache_ref<E>(
    ports: &SeedPorts<'_>,
    repository: RepositoryId,
    instance: Instance,
    path: &Path,
    declared: &BTreeMap<CheckName, Address>,
) -> Result<Address, E>
where
    E: From<CacheRefsError> + From<ChangesetLogError> + From<DerivedDataError>,
{
    if let Some(held) = ports
        .refs
        .workspace_cache_ref(repository, instance, path)
        .await?
    {
        return Ok(held);
    }
    let seed = match main_cache_ref::<E>(ports, repository, path, declared).await? {
        Some(main) => main.tree,
        None => empty_output_tree(),
    };
    Ok(create_workspace_cache_ref(ports.refs, repository, instance, path, seed).await?)
}

/// Creates the workspace cache ref of `path` of `instance` in `repository` at `seed`, for a
/// caller that has read the ref it seeds from. Where the ref is created between the read and the
/// create, returns the tree that was created.
///
/// # Errors
///
/// The failure of the cache refs.
pub async fn create_workspace_cache_ref(
    refs: &dyn CacheRefs,
    repository: RepositoryId,
    instance: Instance,
    path: &Path,
    seed: Address,
) -> Result<Address, CacheRefsError> {
    if refs
        .create_workspace_cache_ref(repository, instance, path, seed)
        .await?
    {
        return Ok(seed);
    }
    Ok(refs
        .workspace_cache_ref(repository, instance, path)
        .await?
        .unwrap_or(seed))
}

/// What a run did to one cache path of its workspace.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CacheOutcome {
    /// The cache path.
    pub path: Path,
    /// The tree the run started from.
    pub started: Address,
    /// The tree the run left.
    pub left: Address,
}

/// Moves the workspace cache ref of each of `caches` of `instance` in `repository` from the tree
/// its run started from to the tree it left. Returns the paths of the refs that did not move
/// because another run moved them meanwhile, whose newer trees stay.
///
/// # Errors
///
/// The failure of the cache refs.
pub async fn move_workspace_cache_refs(
    refs: &dyn CacheRefs,
    repository: RepositoryId,
    instance: Instance,
    caches: &[CacheOutcome],
) -> Result<Vec<Path>, CacheRefsError> {
    let mut stale = Vec::new();
    for cache in caches {
        let moved = refs
            .move_workspace_cache_ref(repository, instance, &cache.path, cache.started, cache.left)
            .await?;
        if !moved {
            stale.push(cache.path.clone());
        }
    }
    Ok(stale)
}

/// Removes the workspace cache refs of `instance` in `repository`, as its closing does.
///
/// # Errors
///
/// The failure of the cache refs.
pub async fn remove_workspace_cache_refs(
    refs: &dyn CacheRefs,
    repository: RepositoryId,
    instance: Instance,
) -> Result<(), CacheRefsError> {
    refs.remove_workspace_cache_refs(repository, instance).await
}
