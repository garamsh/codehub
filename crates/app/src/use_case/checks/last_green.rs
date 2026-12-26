//! Moving `last-green` and each folder's `last-green`: forward along `main` once the checks that
//! hold it back have passed (ADR 0035, ADR 0074).

use std::collections::BTreeMap;

use crate::domain::checks::job::Job;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::path::Path;
use crate::port::driven::checks::check_planning::{CheckPlanning, CheckPlanningError};
use crate::port::driven::index::derived_data::{DerivedData, DerivedDataError};
use crate::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use crate::use_case::checks::first_parent::advance_forward;
use crate::use_case::index::ancestry::is_first_parent_ancestor;

/// Moves the refs of `repository` over `jobs`, the jobs of `changeset`, once no more of them can
/// be settled: `last-green` where every blocking job passed, and the `last-green` of each folder
/// whose own blocking jobs passed. A check passes only where every check it needs passed, so a
/// folder's own jobs also tell of the checks they need in other folders. Then removes the refs of
/// the folders that `last-green` no longer finds checks in.
///
/// # Errors
///
/// The failure of the check planning, the changeset log or derived data.
pub(crate) async fn move_refs<E>(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    planning: &dyn CheckPlanning,
    repository: RepositoryId,
    changeset: Address,
    jobs: &[Job],
) -> Result<(), E>
where
    E: From<CheckPlanningError> + From<ChangesetLogError> + From<DerivedDataError>,
{
    if blocking_checks_passed(jobs) {
        advance::<E>(log, derived, repository, Ref::LastGreen, changeset).await?;
    }
    for (folder, jobs) in by_folder(jobs) {
        if !blocking_checks_passed(jobs.iter().copied()) {
            continue;
        }
        let name = Ref::FolderLastGreen(folder.clone());
        if log.read_ref(repository, name.clone()).await?.is_none()
            && removed_since::<E>(log, derived, planning, repository, &folder, changeset).await?
        {
            continue;
        }
        advance::<E>(log, derived, repository, name, changeset).await?;
    }
    remove_undeclared(log, derived, planning, repository).await
}

/// Whether every blocking job of `jobs` has passed, by a run or from the cache; true where there
/// is none. A skipped job has not passed.
fn blocking_checks_passed<'j>(jobs: impl IntoIterator<Item = &'j Job>) -> bool {
    jobs.into_iter()
        .filter(|job| job.check.blocking)
        .all(|job| job.state.is_passed())
}

/// The jobs of each folder that declares checks, the root left out.
fn by_folder(jobs: &[Job]) -> BTreeMap<Path, Vec<&Job>> {
    let mut folders: BTreeMap<Path, Vec<&Job>> = BTreeMap::new();
    for job in jobs {
        if let Ok(folder) = Path::new(job.check.folder.components().to_vec()) {
            folders.entry(folder).or_default().push(job);
        }
    }
    folders
}

/// Whether `last-green` is past `changeset` at a tree that declares no checks in `folder`, so that
/// a changeset whose checks end late does not bring back a ref that tree removed.
async fn removed_since<E>(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    planning: &dyn CheckPlanning,
    repository: RepositoryId,
    folder: &Path,
    changeset: Address,
) -> Result<bool, E>
where
    E: From<CheckPlanningError> + From<ChangesetLogError> + From<DerivedDataError>,
{
    let Some(green) = log.read_ref(repository, Ref::LastGreen).await? else {
        return Ok(false);
    };
    if green == changeset {
        return Ok(false);
    }
    let declared = by_folder(&planning.of_changeset(repository, green).await?).contains_key(folder);
    Ok(!declared
        && is_first_parent_ancestor::<E>(log, derived, repository, changeset, green).await?)
}

/// Removes each folder's `last-green` that `last-green` has moved beyond, to a tree declaring no
/// checks in that folder. A ref ahead of `last-green` is of a folder declared since, and stays.
async fn remove_undeclared<E>(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    planning: &dyn CheckPlanning,
    repository: RepositoryId,
) -> Result<(), E>
where
    E: From<CheckPlanningError> + From<ChangesetLogError> + From<DerivedDataError>,
{
    let refs = log.folder_refs(repository).await?;
    if refs.is_empty() {
        return Ok(());
    }
    let Some(green) = log.read_ref(repository, Ref::LastGreen).await? else {
        return Ok(());
    };
    let jobs = planning.of_changeset(repository, green).await?;
    let declared = by_folder(&jobs);
    for (folder, target) in refs {
        if declared.contains_key(&folder)
            || target == green
            || !is_first_parent_ancestor::<E>(log, derived, repository, target, green).await?
        {
            continue;
        }
        let name = Ref::FolderLastGreen(folder);
        match log.delete_ref(repository, name, target).await {
            // A ref that moved meanwhile is decided over again at the next settlement.
            Ok(()) | Err(ChangesetLogError::RefMoved { .. }) => {}
            Err(error) => return Err(E::from(error)),
        }
    }
    Ok(())
}

/// Points the ref `name` of `repository` at `candidate`, unless it already points at `candidate`
/// or at a descendant of it, following first parents. Where the ref moves between the read and
/// the compare-and-swap, decides again over where it moved.
async fn advance<E>(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    name: Ref,
    candidate: Address,
) -> Result<(), E>
where
    E: From<ChangesetLogError> + From<DerivedDataError>,
{
    let name = &name;
    advance_forward(
        log,
        derived,
        repository,
        candidate,
        || async { Ok(log.read_ref(repository, name.clone()).await?) },
        |current| async move {
            match log
                .compare_and_swap(repository, name.clone(), current, candidate)
                .await
            {
                Ok(()) => Ok(true),
                Err(ChangesetLogError::RefMoved { .. }) => Ok(false),
                Err(error) => Err(E::from(error)),
            }
        },
    )
    .await
}
