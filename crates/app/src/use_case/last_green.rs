//! Moving `last-green` and each folder's `last-green`: forward along `main` once the checks that
//! hold it back have passed (ADR 0035, ADR 0074).

use std::collections::BTreeMap;

use crate::domain::address::Address;
use crate::domain::job::Job;
use crate::domain::path::Path;
use crate::domain::repository::RepositoryId;
use crate::port::driven::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use crate::port::driven::job_queue::{JobQueue, JobQueueError};
use crate::use_case::first_parent::{advance_forward, descends};

/// Why the refs were not moved.
pub(crate) enum LastGreenError {
    /// The job queue failed.
    Queue(JobQueueError),
    /// The changeset log failed.
    Log(ChangesetLogError),
}

impl From<JobQueueError> for LastGreenError {
    fn from(error: JobQueueError) -> Self {
        Self::Queue(error)
    }
}

impl From<ChangesetLogError> for LastGreenError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}

/// Moves the refs of `repository` over `jobs`, the jobs of `changeset`, once no more of them can
/// be settled: `last-green` where every blocking job passed, and the `last-green` of each folder
/// whose own blocking jobs passed. A check passes only where every check it needs passed, so a
/// folder's own jobs also tell of the checks they need in other folders. Then removes the refs of
/// the folders that `last-green` no longer finds checks in.
///
/// # Errors
///
/// The failure of the job queue or the changeset log.
pub(crate) async fn move_refs(
    log: &dyn ChangesetLog,
    queue: &dyn JobQueue,
    repository: RepositoryId,
    changeset: Address,
    jobs: &[Job],
) -> Result<(), LastGreenError> {
    if blocking_checks_passed(jobs) {
        advance(log, repository, Ref::LastGreen, changeset).await?;
    }
    for (folder, jobs) in by_folder(jobs) {
        if !blocking_checks_passed(jobs.iter().copied()) {
            continue;
        }
        let name = Ref::FolderLastGreen(folder.clone());
        if log.read_ref(repository, name.clone()).await?.is_none()
            && removed_since(log, queue, repository, &folder, changeset).await?
        {
            continue;
        }
        advance(log, repository, name, changeset).await?;
    }
    remove_undeclared(log, queue, repository).await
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
async fn removed_since(
    log: &dyn ChangesetLog,
    queue: &dyn JobQueue,
    repository: RepositoryId,
    folder: &Path,
    changeset: Address,
) -> Result<bool, LastGreenError> {
    let Some(green) = log.read_ref(repository, Ref::LastGreen).await? else {
        return Ok(false);
    };
    if green == changeset {
        return Ok(false);
    }
    let declared = by_folder(&queue.of_changeset(repository, green).await?).contains_key(folder);
    Ok(!declared && descends(log, repository, green, changeset).await?)
}

/// Removes each folder's `last-green` that `last-green` has moved beyond, to a tree declaring no
/// checks in that folder. A ref ahead of `last-green` is of a folder declared since, and stays.
async fn remove_undeclared(
    log: &dyn ChangesetLog,
    queue: &dyn JobQueue,
    repository: RepositoryId,
) -> Result<(), LastGreenError> {
    let refs = log.folder_refs(repository).await?;
    if refs.is_empty() {
        return Ok(());
    }
    let Some(green) = log.read_ref(repository, Ref::LastGreen).await? else {
        return Ok(());
    };
    let jobs = queue.of_changeset(repository, green).await?;
    let declared = by_folder(&jobs);
    for (folder, target) in refs {
        if declared.contains_key(&folder) || !descends(log, repository, green, target).await? {
            continue;
        }
        let name = Ref::FolderLastGreen(folder);
        match log.delete_ref(repository, name, target).await {
            // A ref that moved meanwhile is decided over again at the next settlement.
            Ok(()) | Err(ChangesetLogError::RefMoved { .. }) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Points the ref `name` of `repository` at `candidate`, unless it already points at `candidate`
/// or at a descendant of it, following first parents. Where the ref moves between the read and
/// the compare-and-swap, decides again over where it moved.
async fn advance(
    log: &dyn ChangesetLog,
    repository: RepositoryId,
    name: Ref,
    candidate: Address,
) -> Result<(), ChangesetLogError> {
    let name = &name;
    advance_forward(
        log,
        repository,
        candidate,
        || log.read_ref(repository, name.clone()),
        |current| async move {
            match log
                .compare_and_swap(repository, name.clone(), current, candidate)
                .await
            {
                Ok(()) => Ok(true),
                Err(ChangesetLogError::RefMoved { .. }) => Ok(false),
                Err(error) => Err(error),
            }
        },
    )
    .await
}
