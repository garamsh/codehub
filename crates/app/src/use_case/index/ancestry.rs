//! First-parent ancestry through the skip lists (ADR 0081): recording a changeset's entry when it
//! is appended, and asking whether one changeset is on another's first-parent chain.

use crate::domain::index::ancestry::Skip;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::port::driven::index::derived_data::{DerivedData, DerivedDataError};
use crate::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError};

/// Whether `ancestor` is `descendant` or on its first-parent chain, in a number of reads
/// logarithmic in the distance. For two changesets of `main`, this is whether `descendant` is
/// `ancestor` or later than it.
///
/// # Errors
///
/// The failure of the changeset log or of derived data.
pub async fn is_first_parent_ancestor<E>(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    ancestor: Address,
    descendant: Address,
) -> Result<bool, E>
where
    E: From<ChangesetLogError> + From<DerivedDataError>,
{
    let target = skip_of::<E>(log, derived, repository, ancestor).await?;
    let mut at = descendant;
    loop {
        let skip = skip_of::<E>(log, derived, repository, at).await?;
        match skip.toward(target.depth) {
            Some(next) => at = next,
            None => return Ok(at == ancestor),
        }
    }
}

/// The number of first-parent ancestors of `id`. Of two changesets of `main`, the later has more.
///
/// # Errors
///
/// The failure of the changeset log or of derived data.
pub async fn first_parent_depth<E>(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    id: Address,
) -> Result<u64, E>
where
    E: From<ChangesetLogError> + From<DerivedDataError>,
{
    Ok(skip_of::<E>(log, derived, repository, id).await?.depth)
}

/// Records the entry of the appended changeset `id`, whose first parent is `parent`.
///
/// # Errors
///
/// The failure of the changeset log or of derived data.
pub(crate) async fn record<E>(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    id: Address,
    parent: Option<Address>,
) -> Result<Skip, E>
where
    E: From<ChangesetLogError> + From<DerivedDataError>,
{
    if let Some(parent) = parent {
        skip_of::<E>(log, derived, repository, parent).await?;
    }
    put_child(derived, repository, id, parent)
        .await
        .map_err(E::from)
}

/// The entry of `id`. Where it is not recorded, as for a changeset appended by a server that
/// recorded none, derives and records it after those of each ancestor that lacks one.
async fn skip_of<E>(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    id: Address,
) -> Result<Skip, E>
where
    E: From<ChangesetLogError> + From<DerivedDataError>,
{
    if let Some(skip) = derived.skip(repository, id).await? {
        return Ok(skip);
    }
    let mut lacking = Vec::new();
    let mut at = id;
    loop {
        let parent = log.get(repository, at).await?.parents.first().copied();
        lacking.push((at, parent));
        match parent {
            Some(parent) if derived.skip(repository, parent).await?.is_none() => at = parent,
            _ => break,
        }
    }
    // The entry of `id` is the last one derived, and the loop above ran at least once.
    let mut skip = Skip::ROOT;
    for (changeset, parent) in lacking.into_iter().rev() {
        skip = put_child(derived, repository, changeset, parent).await?;
    }
    Ok(skip)
}

/// Derives and records the entry of `id` from its first parent's, which is recorded.
async fn put_child(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    id: Address,
    parent: Option<Address>,
) -> Result<Skip, DerivedDataError> {
    let skip = match parent {
        None => Skip::ROOT,
        Some(parent_id) => {
            let parent = recorded(derived, repository, parent_id).await?;
            let jumped = match parent.jump {
                Some(jump) => Some(recorded(derived, repository, jump.changeset).await?),
                None => None,
            };
            Skip::child(parent_id, &parent, jumped.as_ref())
        }
    };
    derived.put_skip(repository, id, skip).await?;
    Ok(skip)
}

/// The entry of a changeset that has to be recorded already: every ancestor of a recorded
/// changeset is.
async fn recorded(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    id: Address,
) -> Result<Skip, DerivedDataError> {
    derived
        .skip(repository, id)
        .await?
        .ok_or(DerivedDataError::NotFound(id))
}
