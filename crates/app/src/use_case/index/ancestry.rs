//! First-parent ancestry through the skip lists (ADR 0081): the entry a changeset is written with,
//! and asking whether one changeset is on another's first-parent chain.

use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::ancestry::Skip;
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

/// The entry of a changeset whose first parent is `parent`, for it to be written with. The
/// parent's own is recorded first where it lacks one.
///
/// # Errors
///
/// The failure of the changeset log or of derived data.
pub(crate) async fn entry_on<E>(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    parent: Option<Address>,
) -> Result<Skip, E>
where
    E: From<ChangesetLogError> + From<DerivedDataError>,
{
    if let Some(parent) = parent {
        skip_of::<E>(log, derived, repository, parent).await?;
    }
    child_of(derived, repository, parent).await.map_err(E::from)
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
        skip = child_of(derived, repository, parent).await?;
        derived.put_skip(repository, changeset, skip).await?;
    }
    Ok(skip)
}

/// The entry of a changeset whose first parent is `parent`, derived from the parent's, which is
/// recorded.
async fn child_of(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    parent: Option<Address>,
) -> Result<Skip, DerivedDataError> {
    let Some(id) = parent else {
        return Ok(Skip::ROOT);
    };
    let parent = recorded(derived, repository, id).await?;
    let jumped = match parent.jump {
        Some(jump) => Some(recorded(derived, repository, jump.changeset).await?),
        None => None,
    };
    Ok(Skip::child(id, &parent, jumped.as_ref()))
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
