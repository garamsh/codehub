//! The post-land checks of a landing on `main` (ADR 0035): queuing its checks, expiring jobs,
//! settling an ended job and reverting the changeset of a blocking failure.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use ledger::domain::body::{Permissions, Used};
use ledger::domain::digest::CommitName;
use ledger::domain::field::{Count, Text};
use ledger::domain::landing::{Grounds, MAIN};
use ledger::domain::record::RefPosition;
use ledger::domain::who::{CODEHUB, Who};
use ledger::port::driven::landings::Landings;

use crate::domain::checks::check::{CheckDefinition, CheckScope};
use crate::domain::checks::job::{Job, JobState, Needs, NewJob, Resolution};
use crate::domain::checks::revert::{self, AUTHOR, Revert};
use crate::domain::ledger::changeset::{Change, Changeset};
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::file::File;
use crate::domain::store::path::{Path, Prefix};
use crate::domain::workspaces::draft::{Draft, Instance};
use crate::port::driven::checks::check_definitions::CheckDefinitions;
use crate::port::driven::checks::check_planning::{CheckPlanning, CheckPlanningError};
use crate::port::driven::checks::check_positions::CheckPositions;
use crate::port::driven::checks::job_queue::JobQueue;
use crate::port::driven::checks::owed_checks::{OwedCheck, OwedChecks};
use crate::port::driven::index::derived_data::{DerivedData, DerivedDataError};
use crate::port::driven::ledger::changeset_log::ChangesetLog;
use crate::port::driven::ledger::changeset_log::ChangesetLogError;
use crate::port::driven::organisation::repository_directory::RepositoryDirectory;
use crate::port::driven::store::commits::Commits;
use crate::port::driven::store::content_holds::ContentHolds;
use crate::port::driven::store::object_store::ObjectStore;
use crate::port::driving::checks::jobs::JobsError;
use crate::port::driving::checks::revert::{QueueChecksError, RevertError};
use crate::port::driving::organisation::AccessError;
use crate::port::driving::workspaces::source_control::{LandError, Landing, PathConflict};
use crate::use_case::checks::last_green::move_refs;
use crate::use_case::checks::tree_checks::{
    DefinitionsError, Files, Resolved, definitions_by_folder, read_definitions, resolve,
    tree_files, unreadable_folders,
};
use crate::use_case::checks::visibility::declaring_file;
use crate::use_case::index::read_file::file_at;
use crate::use_case::ledger::land::{
    self, Allowed, LandingJudge, LandingPorts, Request, WholeFiles,
};
use crate::use_case::ledger::landing_attempts::LandingAttempts;

/// Why the checks of a changeset were not planned.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PlanningError {
    /// The checks were not queued.
    Queue(QueueChecksError),
    /// Its definitions could not be read and it was not reverted.
    Revert(RevertError),
}

impl fmt::Display for PlanningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Queue(error) => write!(f, "{error}"),
            Self::Revert(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for PlanningError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Queue(error) => Some(error),
            Self::Revert(error) => Some(error),
        }
    }
}

/// Why an ended job was not settled.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SettleError {
    /// The check planning failed.
    Planning(CheckPlanningError),
    /// The changeset log failed.
    Log(ChangesetLogError),
    /// Derived data failed.
    Derived(DerivedDataError),
    /// A blocking check ended in failure and its changeset was not reverted.
    Revert(RevertError),
}

impl fmt::Display for SettleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Planning(error) => write!(f, "{error}"),
            Self::Log(error) => write!(f, "{error}"),
            Self::Derived(error) => write!(f, "{error}"),
            Self::Revert(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for SettleError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Planning(error) => Some(error),
            Self::Log(error) => Some(error),
            Self::Derived(error) => Some(error),
            Self::Revert(error) => Some(error),
        }
    }
}

impl From<CheckPlanningError> for SettleError {
    fn from(error: CheckPlanningError) -> Self {
        Self::Planning(error)
    }
}

impl From<ChangesetLogError> for SettleError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}

impl From<DerivedDataError> for SettleError {
    fn from(error: DerivedDataError) -> Self {
        Self::Derived(error)
    }
}

impl From<ProgressError> for SettleError {
    fn from(error: ProgressError) -> Self {
        match error {
            ProgressError::Planning(error) => Self::Planning(error),
            ProgressError::Derived(error) => Self::Derived(error),
            ProgressError::Log(error) => Self::Log(error),
        }
    }
}

impl From<RevertError> for SettleError {
    fn from(error: RevertError) -> Self {
        Self::Revert(error)
    }
}

impl From<SettleError> for JobsError {
    fn from(error: SettleError) -> Self {
        match error {
            SettleError::Planning(error) => Self::Planning(error),
            SettleError::Log(error) => Self::Log(error),
            SettleError::Derived(error) => Self::Derived(error),
            SettleError::Revert(error) => Self::Revert(error),
        }
    }
}

/// Why the waiting checks of a changeset were not resolved.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ProgressError {
    /// The check planning failed.
    Planning(CheckPlanningError),
    /// Derived data failed.
    Derived(DerivedDataError),
    /// The changeset log failed.
    Log(ChangesetLogError),
}

impl fmt::Display for ProgressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Planning(error) => write!(f, "{error}"),
            Self::Derived(error) => write!(f, "{error}"),
            Self::Log(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ProgressError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Planning(error) => Some(error),
            Self::Derived(error) => Some(error),
            Self::Log(error) => Some(error),
        }
    }
}

impl From<CheckPlanningError> for ProgressError {
    fn from(error: CheckPlanningError) -> Self {
        Self::Planning(error)
    }
}

impl From<DerivedDataError> for ProgressError {
    fn from(error: DerivedDataError) -> Self {
        Self::Derived(error)
    }
}

impl From<ChangesetLogError> for ProgressError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}

impl From<ProgressError> for QueueChecksError {
    fn from(error: ProgressError) -> Self {
        match error {
            ProgressError::Planning(error) => Self::Planning(error),
            ProgressError::Derived(error) => Self::Derived(error),
            ProgressError::Log(error) => Self::Log(error),
        }
    }
}

impl From<ProgressError> for RevertError {
    fn from(error: ProgressError) -> Self {
        match error {
            ProgressError::Planning(error) => Self::Planning(error),
            ProgressError::Derived(error) => Self::Derived(error),
            ProgressError::Log(error) => Self::Log(error),
        }
    }
}

/// The driven ports the post-land checks are built over.
pub struct PostLandChecksAdapters {
    /// Stores blobs.
    pub objects: Arc<dyn ObjectStore>,
    /// Keeps the SHA-256 of the files stored as chunks.
    pub holds: Arc<dyn ContentHolds>,
    /// Stores derived data.
    pub derived: Arc<dyn DerivedData>,
    /// Stores each commit with its folders.
    pub commits: Arc<dyn Commits>,
    /// Records each landing and moves `main` with it.
    pub landings: Arc<dyn Landings>,
    /// Stores changesets and the refs.
    pub log: Arc<dyn ChangesetLog>,
    /// Finds a repository's organisation.
    pub directory: Arc<dyn RepositoryDirectory>,
    /// Holds the jobs, which expire.
    pub queue: Arc<dyn JobQueue>,
    /// Plans the checks of each landing.
    pub planning: Arc<dyn CheckPlanning>,
    /// Reads the check definitions.
    pub definitions: Arc<dyn CheckDefinitions>,
    /// Holds the entries of the checks landings owe.
    pub owed: Arc<dyn OwedChecks>,
    /// Holds how far along `main` each repository is planned.
    pub positions: Arc<dyn CheckPositions>,
}

/// The post-land checks over the driven ports a landing and the queuing of its checks use, with
/// the number of times a revert that lost the compare-and-swap on `main` is tried.
pub struct PostLandChecks {
    adapters: PostLandChecksAdapters,
    attempts: LandingAttempts,
}

impl PostLandChecks {
    /// Post-land checks over `adapters`, each revert tried at most `attempts` times.
    pub const fn new(adapters: PostLandChecksAdapters, attempts: LandingAttempts) -> Self {
        Self { adapters, attempts }
    }
}

impl PostLandChecks {
    /// Records the checks `owed` names the changeset to define and queues those that need
    /// nothing, unless their key passed already, or moves `last-green` to it where none blocks,
    /// and then deletes its entry. Where its definitions cannot be read, the failure is recorded
    /// as a failed blocking job and the changeset is reverted, with `timestamp` as the revert's
    /// time. It may be done more than once: a check that has a job gets no other, and a changeset
    /// is reverted at most once. The entry stays where this fails.
    ///
    /// # Errors
    ///
    /// [`PlanningError::Queue`] where the checks were not queued, and [`PlanningError::Revert`]
    /// where the revert failed.
    pub async fn queue_owed(&self, owed: OwedCheck, timestamp: i64) -> Result<(), PlanningError> {
        let unreadable = self
            .queue(owed.repository, owed.changeset)
            .await
            .map_err(PlanningError::Queue)?;
        if let Some(failed) = unreadable {
            self.revert_on_blocking_failure(&failed, timestamp)
                .await
                .map_err(PlanningError::Revert)?;
        }
        self.delete_entry(owed).await;
        Ok(())
    }

    /// Deletes the entry of checks that are queued. A failure leaves it for the relay, which
    /// queues nothing twice, so it is logged and fails nothing.
    async fn delete_entry(&self, owed: OwedCheck) {
        if let Err(error) = self.adapters.owed.delete(owed).await {
            tracing::warn!(repository = %owed.repository, changeset = %owed.changeset, %error,
                "an owed-checks entry was not deleted");
        }
    }

    /// Acts on time having passed to `now`: expires the queue's jobs and, for each job that timed
    /// out, resolves the checks of its changeset that wait for it and, where it blocks, reverts the
    /// changeset with `now` as the revert's time.
    ///
    /// # Errors
    ///
    /// The failure of the job queue, or of a revert.
    pub async fn expire(&self, now: i64) -> Result<(), RevertError> {
        for job in self.adapters.queue.expire(now).await? {
            self.resume(job.repository, job.changeset).await?;
            if job.check.blocking {
                self.revert_on_blocking_failure(&job, now).await?;
            }
        }
        Ok(())
    }

    /// What `ended`, a job that has just ended, means for its changeset: the checks that wait for
    /// it are queued, passed from the cache or skipped, a blocking failure reverts the changeset
    /// with `now` as the revert's time, and `last-green` advances where every blocking check of the
    /// changeset has passed.
    ///
    /// # Errors
    ///
    /// The failure of the check planning, derived data or the changeset log, or of a revert.
    pub async fn settle(&self, ended: &Job, now: i64) -> Result<(), SettleError> {
        self.resume(ended.repository, ended.changeset).await?;
        match ended.state {
            JobState::Failed | JobState::TimedOut => {
                if ended.check.blocking {
                    self.revert_on_blocking_failure(ended, now).await?;
                }
            }
            JobState::Waiting
            | JobState::Queued
            | JobState::Running { .. }
            | JobState::Passed
            | JobState::Cancelled
            | JobState::Skipped
            | JobState::Cached => {}
        }
        Ok(())
    }

    /// Settles every waiting check of `changeset` in `repository` whose needs have ended, and
    /// repeats while that settles more, then moves `last-green`, and each folder's `last-green`, to
    /// `changeset` where the checks that hold it back have passed.
    ///
    /// A check whose needs have all passed is keyed: where its key passed in the repository it is
    /// recorded as passed from the cache, with the output tree of the run that passed; otherwise it
    /// is queued. A check any of whose needs failed, timed out, was cancelled or was skipped is
    /// recorded as skipped. A check with no needs is settled where it was recorded, which is how
    /// the checks without needs are queued together.
    ///
    /// # Errors
    ///
    /// The failure of the check planning, derived data or the changeset log.
    pub async fn resume(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<(), RevertError> {
        self.progress(repository, changeset).await?;
        Ok(())
    }

    async fn progress(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<(), ProgressError> {
        let adapters = &self.adapters;
        loop {
            let jobs = adapters
                .planning
                .of_changeset(repository, changeset)
                .await?;
            let mut settled = false;
            for job in jobs.iter().filter(|job| job.state == JobState::Waiting) {
                let Some(resolution) = self.resolution(job, &jobs, changeset).await? else {
                    continue;
                };
                settled |= adapters.planning.resolve(job.id, resolution).await?;
            }
            if !settled {
                move_refs::<ProgressError>(
                    &*adapters.log,
                    &*adapters.derived,
                    &*adapters.planning,
                    repository,
                    changeset,
                    &jobs,
                )
                .await?;
                return Ok(());
            }
        }
    }

    /// What becomes of the waiting `job` among `jobs`, the jobs of its changeset; `None` where a
    /// check it needs has not ended.
    async fn resolution(
        &self,
        job: &Job,
        jobs: &[Job],
        changeset: Address,
    ) -> Result<Option<Resolution>, ProgressError> {
        let adapters = &self.adapters;
        let root = adapters.derived.root(job.repository, changeset).await?;
        let files = Files::Landed {
            derived: &*adapters.derived,
            repository: job.repository,
            root,
        };
        let dependencies = match resolve(&files, &job.check, Needs::of(&job.check, jobs)).await? {
            Resolved::Waiting => return Ok(None),
            Resolved::Skipped => return Ok(Some(Resolution::Skip)),
            Resolved::Ready(dependencies) => dependencies,
        };
        let key = dependencies.key(&job.check);
        Ok(Some(
            match adapters
                .planning
                .passed_with_key(job.repository, key)
                .await?
            {
                Some(output_tree) => Resolution::Cache { key, output_tree },
                None => Resolution::Queue { key },
            },
        ))
    }

    /// Records the checks `landed` defines as waiting and resolves them. Where definitions cannot
    /// be read, records instead a failed job for each folder at fault, and returns that of a folder
    /// whose definitions `landed`'s first parent could read or did not have, which the caller is to
    /// revert for; `None` otherwise, as where the fault was there before `landed`.
    async fn queue(
        &self,
        repository: RepositoryId,
        landed: Address,
    ) -> Result<Option<Job>, QueueChecksError> {
        let adapters = &self.adapters;
        let (organisation, _) = adapters
            .directory
            .names_of(repository)
            .await?
            .ok_or(QueueChecksError::NoRepository(repository))?;
        let job = |check: CheckDefinition| NewJob {
            organisation: organisation.clone(),
            repository,
            changeset: landed,
            check,
        };

        let root = adapters.derived.root(repository, landed).await?;
        let files = tree_files(&*adapters.derived, repository, root).await?;
        let definitions = match read_definitions(
            &*adapters.objects,
            &*adapters.definitions,
            repository,
            &files,
        )
        .await
        {
            Ok(definitions) => definitions,
            Err(DefinitionsError::Objects(error)) => return Err(error.into()),
            Err(DefinitionsError::Unreadable(_)) => {
                let faults = unreadable_folders(
                    &*adapters.objects,
                    &*adapters.definitions,
                    repository,
                    &files,
                )
                .await?;
                let before = self.unreadable_before(repository, landed).await?;
                let file = adapters.definitions.file();
                let mut broken = None;
                for (folder, reason) in faults {
                    let unreadable = job(CheckDefinition::unreadable(&folder, file));
                    let failed = adapters
                        .planning
                        .record_failed(unreadable, reason.into_bytes())
                        .await?;
                    if !before.contains_key(&folder) {
                        broken.get_or_insert(failed);
                    }
                }
                return Ok(broken);
            }
        };

        adapters
            .planning
            .queue(definitions.into_iter().map(job).collect())
            .await?;
        self.progress(repository, landed).await?;
        Ok(None)
    }

    /// The folders whose check definitions the first parent of `landed` could not read either,
    /// none where it has no parent.
    async fn unreadable_before(
        &self,
        repository: RepositoryId,
        landed: Address,
    ) -> Result<BTreeMap<Prefix, String>, QueueChecksError> {
        let adapters = &self.adapters;
        let changeset = adapters.log.get(repository, landed).await?;
        let Some(parent) = changeset.parents.first() else {
            return Ok(BTreeMap::new());
        };
        let root = adapters.derived.root(repository, *parent).await?;
        let files = tree_files(&*adapters.derived, repository, root).await?;
        Ok(unreadable_folders(
            &*adapters.objects,
            &*adapters.definitions,
            repository,
            &files,
        )
        .await?)
    }

    /// Where the blocking check `job` has failed or timed out, reverts its changeset on `main`:
    /// lands a changeset authored by the server that undoes what the changeset changed against its
    /// first parent, through the landing merge, with `timestamp` as its time. It is called wherever
    /// a blocking check ends in failure or in a timeout, or its definitions could not be read.
    ///
    /// The revert is reserved by the check planning before anything lands, and the reservation is kept
    /// where the revert then fails, so a changeset is reverted at most once. It is recorded with
    /// `job`: as landed, or as conflicting with later changes, which lands nothing, or as failed
    /// with the reason where reading or landing it fails, after which the error is returned, or
    /// [`RevertError::Unrecorded`] with both where recording the failure fails too. A landed
    /// revert moved `main`, so its own checks are planned as any landing's. Nothing is reverted where another job of the
    /// changeset holds the reservation, where the changeset is itself a revert the server made, or
    /// where `job` did not fail or time out.
    async fn revert_on_blocking_failure(
        &self,
        job: &Job,
        timestamp: i64,
    ) -> Result<(), RevertError> {
        let adapters = &self.adapters;
        let repository = job.repository;
        let Some(message) = revert::message(job.changeset, job.state) else {
            return Ok(());
        };
        let changeset = adapters.log.get(repository, job.changeset).await?;
        if revert::is_automatic(&changeset) {
            return Ok(());
        }
        if !adapters.planning.reserve_revert(job.id).await? {
            return Ok(());
        }

        let recorded = match self.land_revert(job, changeset, message, timestamp).await {
            Ok(recorded) => recorded,
            Err(error) => {
                let revert = Revert::failed(&error);
                return Err(
                    match adapters.planning.record_revert(job.id, revert).await {
                        Ok(_) => error,
                        Err(recording) => RevertError::Unrecorded {
                            error: Box::new(error),
                            recording,
                        },
                    },
                );
            }
        };

        adapters.planning.record_revert(job.id, recorded).await?;
        Ok(())
    }

    /// Lands the changeset that undoes `changeset`, which `job` reserved the revert of, and
    /// returns what came of it. Nothing is recorded.
    async fn land_revert(
        &self,
        job: &Job,
        changeset: Changeset,
        message: String,
        timestamp: i64,
    ) -> Result<Revert, RevertError> {
        let adapters = &self.adapters;
        let repository = job.repository;
        let parent_root = match changeset.parents.first() {
            Some(parent) => Some(adapters.derived.root(repository, *parent).await?),
            None => None,
        };
        let root = Some(adapters.derived.root(repository, job.changeset).await?);
        let mut before = BTreeMap::new();
        let mut after = BTreeMap::new();
        for path in changeset.changes.keys() {
            if let Some(file) = file_at(&*adapters.derived, repository, parent_root, path).await? {
                before.insert(path.clone(), file);
            }
            if let Some(file) = file_at(&*adapters.derived, repository, root, path).await? {
                after.insert(path.clone(), file);
            }
        }
        let undo: BTreeMap<_, Change> = revert::inverse(&before, &after);

        // No store holds this draft, so it has no instance of its own.
        let staged = Draft {
            instance: Instance::new(0),
            version: 0,
            base: Some(job.changeset),
            description: String::new(),
            recorded_at: timestamp,
            changes: undo,
            actor: None,
        };
        let landing = Landing { message, timestamp };
        let refused = |error: LandError| RevertError::Land(error);
        let (organisation, _) = adapters
            .directory
            .names_of(repository)
            .await
            .map_err(|error| refused(AccessError::from(error).into()))?
            .ok_or_else(|| refused(AccessError::RepositoryNotFound(repository).into()))?;
        let of = Count::new(repository.value()).map_err(|error| refused(error.into()))?;
        let undone = CommitName::Stored(*job.changeset.digest());
        let position = adapters
            .landings
            .arrived_at(of, &undone)
            .await
            .map_err(|error| refused(error.into()))?;
        let request = Request {
            repository,
            organisation: &organisation,
            who: Who::principal(CODEHUB),
            author: AUTHOR.to_owned(),
            attempt: land::new_attempt(timestamp).map_err(refused)?,
            draft: None,
            // None for a landing of a server that recorded none.
            undoes: position.map(|position| RefPosition {
                reference: Text::from(MAIN),
                position,
            }),
        };
        let judge = RevertedChecks {
            objects: &*adapters.objects,
            derived: &*adapters.derived,
            definitions: &*adapters.definitions,
            directory: &*adapters.directory,
            repository,
            parent: parent_root,
        };
        let ports = LandingPorts {
            objects: &*adapters.objects,
            holds: &*adapters.holds,
            log: &*adapters.log,
            derived: &*adapters.derived,
            commits: &*adapters.commits,
            landings: &*adapters.landings,
        };
        let landed = land::land(
            ports,
            &request,
            &staged,
            &landing,
            self.attempts,
            &WholeFiles::default(),
            &judge,
        )
        .await
        .and_then(|recorded| land::landed(&recorded, request.attempt));
        match landed {
            Ok(landed) => Ok(Revert::Landed(landed.changeset)),
            Err(LandError::Conflicts(conflicts)) => {
                Ok(Revert::Conflicted(conflicts.into_keys().collect()))
            }
            Err(error) => Err(RevertError::Land(error)),
        }
    }
}

/// Judges a revert by the checks of the tree its merge makes (ADR 0112). A revert is a 3-way
/// merge, and no landing of its author's is judged for what the merge makes: the reverted
/// changeset's lines can leave text of a later landing standing as a check that neither `main`
/// nor the reverted changeset's parent defined, and undoing a narrowed check can widen, through
/// `needs`, the scope of a check a later landing added. Every check of the merged tree must be
/// defined as it is, with a scope that covers its scope there, on `main` or in the reverted
/// changeset's parent; the check file of one that is not conflicts, so the revert lands nothing
/// and is recorded as conflicting.
struct RevertedChecks<'a> {
    objects: &'a dyn ObjectStore,
    derived: &'a dyn DerivedData,
    definitions: &'a dyn CheckDefinitions,
    directory: &'a dyn RepositoryDirectory,
    repository: RepositoryId,
    /// The root of the reverted changeset's first parent, none where it has none.
    parent: Option<Address>,
}

impl RevertedChecks<'_> {
    /// The files of the tree at `root`, none where there is no tree.
    async fn files(&self, root: Option<Address>) -> Result<BTreeMap<Path, File>, LandError> {
        match root {
            Some(root) => Ok(tree_files(self.derived, self.repository, root).await?),
            None => Ok(BTreeMap::new()),
        }
    }

    /// Every check the tree `files` defines, a check file that cannot be parsed defining none,
    /// since such a file defines no check that runs.
    async fn defined(
        &self,
        files: &BTreeMap<Path, File>,
    ) -> Result<Vec<CheckDefinition>, LandError> {
        Ok(
            definitions_by_folder(self.objects, self.definitions, self.repository, files, None)
                .await?
                .into_values()
                .flatten()
                .collect(),
        )
    }
}

/// Whether `definitions` define `check` as it is, with a scope among them that covers `scope`.
fn judged_in(check: &CheckDefinition, scope: &CheckScope, definitions: &[CheckDefinition]) -> bool {
    definitions.contains(check) && CheckScope::of(check, definitions).covers(scope)
}

impl LandingJudge for RevertedChecks<'_> {
    /// Nobody's permission: codehub reverts by itself what a check failed (ADR 0128).
    async fn allow(
        &self,
        _grounds: &Grounds,
        _read: Instant,
        paths: &BTreeSet<&Path>,
    ) -> Result<Allowed, LandError> {
        Ok(Allowed {
            used: Used {
                paths: paths
                    .iter()
                    .map(|path| Text::new(path.to_bytes()))
                    .collect(),
                permissions: Permissions::Nobodys,
            },
            answers_until: None,
        })
    }

    /// A revert lands whatever `main` holds.
    fn tells_unchanged(&self) -> bool {
        false
    }

    async fn forget(&self) -> Result<(), LandError> {
        let here = self.directory.names_of(self.repository).await;
        match here.map_err(AccessError::from)? {
            Some(_) => Ok(()),
            None => Err(AccessError::RepositoryNotFound(self.repository).into()),
        }
    }

    /// Refuses with [`LandError::Conflicts`], each [`PathConflict::UnjudgedCheck`], the check file
    /// of each check of the merged tree that neither `main` nor the reverted changeset's parent
    /// defines as it is with a scope covering the one it has in the merged tree.
    async fn judge(
        &self,
        main: Option<Address>,
        changes: &BTreeMap<Path, Change>,
    ) -> Result<(), LandError> {
        let main = match main {
            Some(main) => Some(self.derived.root(self.repository, main).await?),
            None => None,
        };
        let on_main = self.files(main).await?;
        let mut merged = on_main.clone();
        for (path, change) in changes {
            match change {
                Change::File(file) => {
                    merged.insert(path.clone(), *file);
                }
                Change::Deletion => {
                    merged.remove(path);
                }
            }
        }
        let merged = self.defined(&merged).await?;
        let on_main = self.defined(&on_main).await?;
        let before = self.defined(&self.files(self.parent).await?).await?;
        let file = self.definitions.file();
        let mut conflicts = BTreeMap::new();
        for check in &merged {
            let scope = CheckScope::of(check, &merged);
            if !judged_in(check, &scope, &on_main) && !judged_in(check, &scope, &before) {
                conflicts.insert(
                    declaring_file(&check.folder, file),
                    PathConflict::UnjudgedCheck,
                );
            }
        }
        if conflicts.is_empty() {
            Ok(())
        } else {
            Err(LandError::Conflicts(conflicts))
        }
    }
}
