//! The jobs of runs: what a runner is sent when it takes one, and what the server does when the
//! runner reports it (ADR 0051).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::domain::checks::job::JobId;
use crate::domain::checks::job_token::JobToken;
use crate::domain::checks::pool::RunnerStatement;
use crate::domain::checks::run::{
    NewRun, NotWritten, Run, RunOutcome, RunReport, RunResult, RunState, WriteBack,
};
use crate::domain::checks::runner::RegistrationId;
use crate::domain::ledger::changeset::Change;
use crate::domain::organisation::actor::Act;
use crate::domain::organisation::principal::Caller;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::file::File;
use crate::domain::store::path::{Path, Prefix};
use crate::domain::store::upload::HeldBy;
use crate::domain::workspaces::draft::{Draft, DraftId, Edit};
use crate::port::driven::checks::cache_refs::CacheRefs;
use crate::port::driven::checks::job_queue::{JobQueue, JobQueueError, Reporter};
use crate::port::driven::index::derived_data::DerivedData;
use crate::port::driven::organisation::authorisation_decision::AuthorisationDecision;
use crate::port::driven::organisation::membership::Access;
use crate::port::driven::organisation::principal_directory::PrincipalDirectory;
use crate::port::driven::organisation::repository_directory::RepositoryDirectory;
use crate::port::driven::store::collection_marks::{CollectionMarks, Unmarked};
use crate::port::driven::store::content_holds::ContentHolds;
use crate::port::driven::store::object_store::ObjectStore;
use crate::port::driven::workspaces::draft_store::{DraftStore, DraftStoreError};
use crate::port::driving::checks::jobs::{ClaimedCache, ClaimedFile, ClaimedRun, JobsError};
use crate::port::driving::organisation::AccessError;
use crate::port::driving::store::file_refusal::DEFAULT_MAX_FILE_SIZE;
use crate::use_case::checks::cache_refs::{CacheOutcome, move_workspace_cache_refs};
use crate::use_case::checks::jobs::{claimed_file, covered, relative, sent, store_tree, walk_tree};
use crate::use_case::checks::runs::workspace_files;
use crate::use_case::index::list_files::files_under;
use crate::use_case::organisation::principals::known_principal;
use crate::use_case::organisation::require_paths;
use crate::use_case::store::stored_file::{Nameable, first_defect, keep};

/// Hands out the jobs of runs and ends them.
pub(crate) struct RunJobs {
    queue: Arc<dyn JobQueue>,
    cache_refs: Arc<dyn CacheRefs>,
    objects: Arc<dyn ObjectStore>,
    derived: Arc<dyn DerivedData>,
    drafts: Arc<dyn DraftStore>,
    authorisation: Arc<dyn AuthorisationDecision>,
    directory: Arc<dyn RepositoryDirectory>,
    principals: Arc<dyn PrincipalDirectory>,
    holds: Arc<dyn ContentHolds>,
    marks: Arc<dyn CollectionMarks>,
    max_file_size: u64,
}

impl RunJobs {
    #[expect(
        clippy::too_many_arguments,
        reason = "the one caller passes each port once, taken apart from the jobs' adapters"
    )]
    pub(crate) fn new(
        queue: Arc<dyn JobQueue>,
        cache_refs: Arc<dyn CacheRefs>,
        objects: Arc<dyn ObjectStore>,
        derived: Arc<dyn DerivedData>,
        drafts: Arc<dyn DraftStore>,
        authorisation: Arc<dyn AuthorisationDecision>,
        directory: Arc<dyn RepositoryDirectory>,
        principals: Arc<dyn PrincipalDirectory>,
        holds: Arc<dyn ContentHolds>,
    ) -> Self {
        Self {
            queue,
            cache_refs,
            objects,
            derived,
            drafts,
            authorisation,
            directory,
            principals,
            holds,
            marks: Arc::new(Unmarked),
            max_file_size: DEFAULT_MAX_FILE_SIZE,
        }
    }

    /// These run jobs keeping what a report names from collection by `marks`, through which
    /// `objects` writes (ADR 0083).
    pub(crate) fn with_collection_marks(
        self,
        objects: Arc<dyn ObjectStore>,
        marks: Arc<dyn CollectionMarks>,
    ) -> Self {
        Self {
            objects,
            marks,
            ..self
        }
    }

    pub(crate) fn with_max_file_size(self, max_file_size: u64) -> Self {
        Self {
            max_file_size,
            ..self
        }
    }

    /// Takes the oldest queued run `registrations` may take, with the files it is sent.
    pub(crate) async fn claim(
        &self,
        registrations: &[RegistrationId],
        runner: &RunnerStatement,
        token: JobToken,
        now: i64,
        lease: i64,
    ) -> Result<Option<ClaimedRun>, JobsError> {
        let Some(run) = self
            .queue
            .claim_run(registrations, runner, now, lease, token.hash())
            .await?
        else {
            return Ok(None);
        };
        let (files, caches) = self.files(&run).await?;
        Ok(Some(ClaimedRun {
            run,
            token,
            files,
            caches,
        }))
    }

    /// The files and cache files `run` is sent, each with a grant to download it.
    pub(crate) async fn files(
        &self,
        run: &Run,
    ) -> Result<(Vec<ClaimedFile>, Vec<ClaimedCache>), JobsError> {
        let repository = run.request.repository;
        let mut files = Vec::new();
        for (path, file) in &run.request.files {
            files.push(claimed_file(&*self.objects, repository, path.clone(), *file).await?);
        }
        let mut caches = Vec::new();
        for (path, tree) in &run.request.caches {
            let mut cached = Vec::new();
            for (inside, file) in walk_tree::<JobsError>(&*self.objects, repository, *tree).await? {
                cached.push(claimed_file(&*self.objects, repository, inside, file).await?);
            }
            caches.push(ClaimedCache {
                path: path.clone(),
                files: cached,
            });
        }
        Ok((files, caches))
    }

    /// Ends `held`, a running run, with the `report` of its own agent, whose token `reporter`
    /// names. Unlike a runner's, the report ends nothing where it names an object the store lacks
    /// or the claim has since lost the run.
    pub(crate) async fn report_by_job(
        &self,
        runners: &[RegistrationId],
        held: Run,
        report: RunReport,
        reporter: Reporter,
        now: i64,
        lease: i64,
    ) -> Result<(), JobsError> {
        bound_changes(&held.request, &report.changes)?;
        if !self.stored(&held, &report).await? {
            return Err(JobsError::Unstored);
        }
        let held = match self
            .queue
            .begin_report(held.id, runners, now, lease, reporter)
            .await
        {
            Ok(held) => held,
            Err(JobQueueError::NotFound(_)) => return Err(JobsError::TokenRefused),
            Err(error) => return Err(error.into()),
        };
        self.finish(runners, held, report).await
    }

    /// Takes `report` of `held`, which one of `runners` holds. A running run moves to reporting,
    /// where its principal can no longer cancel it, before anything is written. A run that
    /// stopped takes the report's streams, counts and output tree, and nothing is written.
    pub(crate) async fn report(
        &self,
        runners: &[RegistrationId],
        held: Run,
        report: RunReport,
        now: i64,
        lease: i64,
    ) -> Result<(), JobsError> {
        let held = match held.state {
            RunState::Running { .. } => {
                bound_changes(&held.request, &report.changes)?;
                match self
                    .queue
                    .begin_report(held.id, runners, now, lease, Reporter::Runner)
                    .await
                {
                    Ok(held) => held,
                    // The principal cancelled it, or it timed out, since it was read.
                    Err(JobQueueError::NotFound(_)) => {
                        self.queue.held_run(held.id, runners).await?
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            RunState::Queued
            | RunState::Reporting { .. }
            | RunState::Cancelled
            | RunState::TimedOut
            | RunState::Finished => held,
        };
        if matches!(held.state, RunState::Reporting { .. }) {
            self.finish(runners, held, report).await
        } else {
            self.record_stopped(runners, held, report).await
        }
    }

    /// Records what the runner reported of `held`, which was cancelled or timed out, and writes
    /// nothing.
    async fn record_stopped(
        &self,
        runners: &[RegistrationId],
        held: Run,
        report: RunReport,
    ) -> Result<(), JobsError> {
        let report = RunReport {
            changes: BTreeMap::new(),
            ..report
        };
        let mut result = if held.state == RunState::Cancelled {
            RunResult::unreported(RunOutcome::Cancelled, NotWritten::Cancelled)
        } else {
            RunResult::unreported(RunOutcome::TimedOut, NotWritten::TimedOut)
        };
        if self.stored(&held, &report).await? {
            let (output_tree, _) = self.output_tree(&held.request, &report).await?;
            result.stdout = report.stdout;
            result.stderr = report.stderr;
            result.objects = report.objects;
            result.output_tree = Some(output_tree);
        }
        self.queue.complete_run(held.id, runners, result).await?;
        Ok(())
    }

    /// The output tree of `report` and the files left under the run's cache paths.
    async fn output_tree(
        &self,
        request: &NewRun,
        report: &RunReport,
    ) -> Result<(Address, BTreeMap<Path, File>), JobsError> {
        let outputs: Vec<Prefix> = request.outputs.iter().cloned().map(Prefix::from).collect();
        let caches: Vec<Prefix> = request.caches.keys().cloned().map(Prefix::from).collect();
        let mut left = covered(&report.outputs, &outputs);
        let cache_files = covered(&report.caches, &caches);
        left.extend(cache_files.clone());
        let tree = store_tree(&*self.objects, request.repository, left).await?;
        Ok((tree, cache_files))
    }

    /// Writes `report`'s changes back, moves the cache refs and finishes `held`, which is
    /// reporting.
    async fn finish(
        &self,
        runners: &[RegistrationId],
        held: Run,
        report: RunReport,
    ) -> Result<(), JobsError> {
        let request = &held.request;
        let repository = request.repository;
        if !self.stored(&held, &report).await? {
            let result =
                RunResult::unreported(RunOutcome::ExecutorFailed, NotWritten::ExecutorFailed);
            self.queue.complete_run(held.id, runners, result).await?;
            return Ok(());
        }
        let (output_tree, cache_files) = self.output_tree(request, &report).await?;
        let write_back = match report.outcome {
            RunOutcome::Exited => self.write_back(&held, &report.changes).await?,
            RunOutcome::TimedOut => not_written(NotWritten::TimedOut),
            RunOutcome::Cancelled => not_written(NotWritten::Cancelled),
            RunOutcome::ExecutorFailed => not_written(NotWritten::ExecutorFailed),
        };
        // A landing removes its instance's cache refs, so the swap finds none for a closed one.
        if report.outcome == RunOutcome::Exited {
            let mut moved = Vec::new();
            for (path, started) in &request.caches {
                let prefix = Prefix::from(path.clone());
                let files = cache_files
                    .iter()
                    .filter_map(|(file, content)| Some((relative(&prefix, file)?, *content)))
                    .collect();
                let tree = store_tree(&*self.objects, repository, files).await?;
                moved.push(CacheOutcome {
                    path: path.clone(),
                    started: *started,
                    left: tree,
                });
            }
            move_workspace_cache_refs(&*self.cache_refs, repository, request.instance, &moved)
                .await?;
        }
        let result = RunResult {
            outcome: report.outcome,
            exit_code: report.exit_code,
            stdout: report.stdout,
            stderr: report.stderr,
            objects: report.objects,
            output_tree: Some(output_tree),
            changes: report.changes,
            refused: report.refused,
            write_back,
        };
        self.queue.complete_run(held.id, runners, result).await?;
        Ok(())
    }

    /// What `run` may name in its report without holding it (ADR 0113): what it was sent, and
    /// each chunk of that.
    pub(crate) async fn sent(&self, run: &Run) -> Result<BTreeSet<Address>, JobsError> {
        let repository = run.request.repository;
        let mut files: Vec<File> = run.request.files.values().copied().collect();
        for tree in run.request.caches.values() {
            files.extend(
                walk_tree::<JobsError>(&*self.objects, repository, *tree)
                    .await?
                    .into_values(),
            );
        }
        Ok(sent(&*self.objects, repository, files).await?)
    }

    /// Whether every stream the report of `run` names is in the object store, and every file it
    /// names may enter a tree; each object one the run holds by an accepted upload or was sent.
    async fn stored(&self, run: &Run, report: &RunReport) -> Result<bool, JobsError> {
        let repository = run.request.repository;
        let streams: Vec<Address> = report
            .stdout
            .iter()
            .chain(&report.stderr)
            .map(|stream| stream.address)
            .collect();
        let changed: Vec<(&Path, File)> = report
            .changes
            .iter()
            .filter_map(|(path, change)| match change {
                Change::File(file) => Some((path, *file)),
                Change::Deletion => None,
            })
            .collect();
        let files: Vec<(&Path, File)> = report
            .outputs
            .iter()
            .chain(&report.caches)
            .map(|file| (&file.path, file.file))
            .chain(changed.iter().copied())
            .collect();
        // A runner's report names no object, and is answered without reading what the run was
        // sent.
        if streams.is_empty() && files.is_empty() {
            return Ok(true);
        }
        let nameable = Nameable {
            holds: &*self.holds,
            held_by: HeldBy::Job(JobId::new(run.id.value())),
            readable: self.sent(run).await?,
        };
        if nameable
            .first_unnamed(repository, &streams)
            .await?
            .is_some()
        {
            return Ok(false);
        }
        if keep(&*self.marks, repository, &streams).await?.is_some() {
            return Ok(false);
        }
        for stream in &streams {
            if !self.objects.exists(repository, *stream).await? {
                return Ok(false);
            }
        }
        if first_defect(
            &*self.objects,
            &*self.marks,
            repository,
            files,
            self.max_file_size,
            &nameable,
        )
        .await?
        .is_some()
        {
            return Ok(false);
        }
        // Its outputs and caches are not source (ADR 0113 "Layout"); its changes are.
        Ok(nameable
            .first_unregistered(repository, changed.iter().map(|(_, file)| *file))
            .await?
            .is_none())
    }

    /// The workspace of `held`'s principal, where it is still the instance `held` started in.
    async fn open_draft(&self, held: &Run) -> Result<Option<Draft>, JobsError> {
        let id = DraftId {
            principal: held.request.principal,
            name: held.request.draft.clone(),
        };
        match self.drafts.get(held.request.repository, &id).await {
            Ok(draft) if draft.instance == held.request.instance => Ok(Some(draft)),
            Ok(_) | Err(DraftStoreError::NotFound(_)) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Writes `changes` to the workspace `draft` as one snapshot, where ADR 0051 lets it.
    async fn write_back(
        &self,
        held: &Run,
        changes: &BTreeMap<Path, Change>,
    ) -> Result<WriteBack, JobsError> {
        if changes.is_empty() {
            return Ok(WriteBack::Written { paths: Vec::new() });
        }
        let request = &held.request;
        let Some(draft) = self.open_draft(held).await? else {
            return Ok(refused(NotWritten::InstanceClosed, Vec::new()));
        };
        if draft.version != request.version {
            return self.moved(held).await;
        }
        let repository = request.repository;
        let Some((organisation, name)) = self
            .directory
            .names_of(repository)
            .await
            .map_err(AccessError::from)?
        else {
            return Err(AccessError::RepositoryNotFound(repository).into());
        };
        // The write-back is decided for the call that started the run: its principal, and the
        // actor and its token's scope, which the run keeps since the token has expired by now
        // (ADR 0102).
        let principal = known_principal(&*self.principals, request.principal).await?;
        let starter = match &request.actor {
            None => Caller::from(principal),
            Some(actor) => Caller::acting(
                principal,
                Act::recorded(actor.clone(), request.scope.clone()),
            ),
        };
        match require_paths(
            &*self.authorisation,
            &starter,
            &organisation,
            &name,
            repository,
            Access::Write,
            changes.keys(),
        )
        .await
        {
            Ok(()) => {}
            Err(AccessError::PathsDenied { paths, .. }) => {
                return Ok(refused(
                    NotWritten::WriteDenied,
                    paths.into_iter().collect(),
                ));
            }
            // A bot's token that did not delegate `write` is denied every changed path.
            Err(AccessError::Denied(_)) => {
                return Ok(refused(
                    NotWritten::WriteDenied,
                    changes.keys().cloned().collect(),
                ));
            }
            Err(error) => return Err(error.into()),
        }
        let mut edits = BTreeMap::new();
        for (path, change) in changes {
            let base = self.base_file(repository, draft.base, path).await?;
            let edit = match (change, base) {
                (Change::File(file), Some(base)) if *file == base => Edit::Restore,
                (Change::Deletion, None) => Edit::Restore,
                (change, _) => Edit::Record(*change),
            };
            edits.insert(path.clone(), edit);
        }
        let id = DraftId {
            principal: request.principal,
            name: request.draft.clone(),
        };
        match self
            .drafts
            .record(repository, &id, request.instance, request.version, edits)
            .await
        {
            Ok(()) => Ok(WriteBack::Written {
                paths: changes.keys().cloned().collect(),
            }),
            Err(DraftStoreError::Moved { .. }) => self.moved(held).await,
            Err(DraftStoreError::NotFound(_)) => {
                Ok(refused(NotWritten::InstanceClosed, Vec::new()))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// The file at `path` in the changeset `base`, where it holds one.
    async fn base_file(
        &self,
        repository: RepositoryId,
        base: Option<Address>,
        path: &Path,
    ) -> Result<Option<File>, JobsError> {
        let Some(base) = base else {
            return Ok(None);
        };
        let root = self.derived.root(repository, base).await?;
        let found = files_under(
            &*self.derived,
            repository,
            root,
            &Prefix::from(path.clone()),
        )
        .await?;
        Ok(found
            .into_iter()
            .find(|(found, _)| found == path)
            .map(|(_, file)| file))
    }

    /// Why `held` was not written where the workspace moved: read again now, the instance may
    /// have closed since, and otherwise the paths under the run's prefix whose files it holds
    /// otherwise than the run was sent them.
    async fn moved(&self, held: &Run) -> Result<WriteBack, JobsError> {
        let request = &held.request;
        let Some(draft) = self.open_draft(held).await? else {
            return Ok(refused(NotWritten::InstanceClosed, Vec::new()));
        };
        let now =
            workspace_files(&*self.derived, request.repository, &draft, &request.prefix).await?;
        let mut paths: Vec<Path> = now
            .iter()
            .filter(|(path, file)| request.files.get(*path) != Some(*file))
            .map(|(path, _)| path.clone())
            .collect();
        paths.extend(
            request
                .files
                .keys()
                .filter(|path| !now.contains_key(*path))
                .cloned(),
        );
        paths.sort();
        Ok(refused(NotWritten::WorkspaceMoved, paths))
    }
}

/// Refuses `changes` that name a path the run was neither sent nor allowed to add, or that lies
/// under one of its cache paths: the server writes only what the run could have changed.
fn bound_changes(request: &NewRun, changes: &BTreeMap<Path, Change>) -> Result<(), JobsError> {
    let adds: Vec<Prefix> = request.add.iter().cloned().map(Prefix::from).collect();
    let caches: Vec<Prefix> = request.caches.keys().cloned().map(Prefix::from).collect();
    let unbound: Vec<Path> = changes
        .keys()
        .filter(|path| {
            let allowed =
                request.files.contains_key(*path) || adds.iter().any(|add| add.covers(path));
            !allowed || caches.iter().any(|cache| cache.covers(path))
        })
        .cloned()
        .collect();
    if unbound.is_empty() {
        Ok(())
    } else {
        Err(JobsError::UnboundChanges(unbound))
    }
}

fn not_written(reason: NotWritten) -> WriteBack {
    refused(reason, Vec::new())
}

fn refused(reason: NotWritten, paths: Vec<Path>) -> WriteBack {
    WriteBack::NotWritten { reason, paths }
}
