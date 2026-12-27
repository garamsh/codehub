//! The jobs driving port, served by the runner registry, the job queue, the check planning, the
//! cache refs, the object store, derived data and the changeset log it is given.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::domain::checks::check::{CheckDefinition, CheckScope};
use crate::domain::checks::job::{
    CacheKey, End, Heartbeat, Job, JobId, JobResult, Needs, Outcome, Produced, ProducedFile,
    empty_output_tree, output_tail,
};
use crate::domain::checks::job_token::{JOB_TOKEN_BYTES, JobToken};
use crate::domain::checks::pool::RunnerStatement;
use crate::domain::checks::run::{RunId, RunOutcome, RunReport};
use crate::domain::checks::runner::{Registration, RegistrationId};
use crate::domain::checks::secret::{SecretName, SecretValue};
use crate::domain::ledger::changeset::Change;
use crate::domain::organisation::principal::Caller;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::encoding::DecodeError;
use crate::domain::store::file::File;
use crate::domain::store::path::{Path, PathError, Prefix};
use crate::domain::store::tree::{Tree, derive};
use crate::domain::store::upload::{HeldBy, RegisteredFileId, UploadId};
use crate::port::driven::checks::cache_refs::CacheRefs;
use crate::port::driven::checks::check_planning::CheckPlanning;
use crate::port::driven::checks::identity_token_issuance::{IdentityClaims, IdentityTokenIssuance};
use crate::port::driven::checks::job_queue::{
    JobKind, JobQueue, JobQueueError, Reporter, TokenClaim,
};
use crate::port::driven::checks::runner_registry::RunnerRegistry;
use crate::port::driven::index::derived_data::DerivedData;
use crate::port::driven::ledger::changeset_log::ChangesetLog;
use crate::port::driven::organisation::authorisation_decision::AuthorisationDecision;
use crate::port::driven::organisation::principal_directory::PrincipalDirectory;
use crate::port::driven::organisation::repository_directory::RepositoryDirectory;
use crate::port::driven::store::collection_marks::{CollectionMarks, Unmarked};
use crate::port::driven::store::content_holds::{ContentHolds, Registered};
use crate::port::driven::store::incoming_uploads::IncomingUploads;
use crate::port::driven::store::object_store::{Holder, ObjectStore, ObjectStoreError};
use crate::port::driven::workspaces::draft_store::DraftStore;
use crate::port::driving::checks::job_api::{AgentReport, Description, JobApi};
use crate::port::driving::checks::jobs::{
    Claimed, ClaimedFile, ClaimedRun, Jobs, JobsError, Upload, UploadAnswer,
};
use crate::port::driving::organisation::AccessError;
use crate::port::driving::store::file_refusal::DEFAULT_MAX_FILE_SIZE;
use crate::port::driving::store::upload::{Acceptance, Registering};
use crate::use_case::checks::cache_refs::{AdvancePorts, advance};
use crate::use_case::checks::post_land_checks::PostLandChecks;
use crate::use_case::checks::run_jobs::RunJobs;
use crate::use_case::checks::secrets::JobSecretVault;
use crate::use_case::checks::tree_checks::{Files, Resolved, resolve, walk_files};
use crate::use_case::store::kept_objects::KeptObjects;
use crate::use_case::store::large_files::{register, registered};
use crate::use_case::store::stored_file::{
    self, Nameable, chunk_addresses, chunk_downloads, first_defect,
};
use crate::use_case::store::upload::{UploadPorts, accept, grant_uploads};

/// The driven ports the jobs are built over.
pub struct JobsAdapters {
    /// Finds the callers' registrations.
    pub registry: Arc<dyn RunnerRegistry>,
    /// Holds the jobs.
    pub queue: Arc<dyn JobQueue>,
    /// Plans the checks, whose jobs of a changeset it lists.
    pub planning: Arc<dyn CheckPlanning>,
    /// Holds the cache refs.
    pub cache_refs: Arc<dyn CacheRefs>,
    /// Stores blobs.
    pub objects: Arc<dyn ObjectStore>,
    /// The store's `incoming/`, where uploads go until they are accepted.
    pub incoming: Arc<dyn IncomingUploads>,
    /// Who holds what each accepted upload brought.
    pub holds: Arc<dyn ContentHolds>,
    /// Stores derived data.
    pub derived: Arc<dyn DerivedData>,
    /// Stores changesets and `last-green`.
    pub log: Arc<dyn ChangesetLog>,
    /// Stores drafts, which a run's changes are written back to.
    pub drafts: Arc<dyn DraftStore>,
    /// Says what a run's principal may write.
    pub authorisation: Arc<dyn AuthorisationDecision>,
    /// Finds a repository's organisation and name.
    pub directory: Arc<dyn RepositoryDirectory>,
    /// Finds the identity a run's principal is decided by.
    pub principals: Arc<dyn PrincipalDirectory>,
}

/// How check jobs' identity tokens are issued (ADR 0094).
#[derive(Clone)]
pub struct IdentityTokens {
    /// Signs them.
    pub issuance: Arc<dyn IdentityTokenIssuance>,
    /// Who they are for, the `aud` of every token.
    pub audience: String,
    /// How long each is valid from its issue, in seconds.
    pub lifetime: u32,
}

/// The ref every check's job runs on: its changeset has landed on `main` (ADR 0035).
const CHECKED_REF: &str = "main";

/// Jobs served to registered runners, each claim holding its job for `lease` seconds. A blocking
/// job that ends in failure or in a timeout has its changeset reverted. The jobs of runs are
/// served as ADR 0051 says.
pub struct JobsService {
    registry: Arc<dyn RunnerRegistry>,
    queue: Arc<dyn JobQueue>,
    planning: Arc<dyn CheckPlanning>,
    cache_refs: Arc<dyn CacheRefs>,
    objects: Arc<dyn ObjectStore>,
    incoming: Arc<dyn IncomingUploads>,
    holds: Arc<dyn ContentHolds>,
    derived: Arc<dyn DerivedData>,
    log: Arc<dyn ChangesetLog>,
    checks: Arc<PostLandChecks>,
    runs: RunJobs,
    marks: Arc<dyn CollectionMarks>,
    lease: i64,
    max_file_size: u64,
    secrets: Option<JobSecretVault>,
    directory: Arc<dyn RepositoryDirectory>,
    identity_tokens: Option<IdentityTokens>,
}

impl JobsService {
    /// These jobs keeping from collection, by `marks`, the files a runner reports and the trees
    /// they are stored in (ADR 0083). Until this is called nothing is kept, which is right only
    /// where nothing collects.
    #[must_use]
    pub fn with_collection_marks(self, marks: Arc<dyn CollectionMarks>) -> Self {
        let objects: Arc<dyn ObjectStore> = Arc::new(KeptObjects {
            objects: self.objects,
            marks: Arc::clone(&marks),
        });
        Self {
            runs: self
                .runs
                .with_collection_marks(Arc::clone(&objects), Arc::clone(&marks)),
            objects,
            marks,
            ..self
        }
    }

    /// These jobs taking files of at most `max_file_size` bytes from a runner.
    #[must_use]
    pub fn with_max_file_size(self, max_file_size: u64) -> Self {
        Self {
            runs: self.runs.with_max_file_size(max_file_size),
            max_file_size,
            ..self
        }
    }

    /// Jobs over `adapters`, where a claim or a heartbeat holds a job for `lease` seconds and the
    /// ending of a job is settled by `checks`.
    pub fn new(adapters: JobsAdapters, checks: Arc<PostLandChecks>, lease: i64) -> Self {
        let JobsAdapters {
            registry,
            queue,
            planning,
            cache_refs,
            objects,
            incoming,
            holds,
            derived,
            log,
            drafts,
            authorisation,
            directory,
            principals,
        } = adapters;
        let runs = RunJobs::new(
            Arc::clone(&queue),
            Arc::clone(&cache_refs),
            Arc::clone(&objects),
            Arc::clone(&derived),
            drafts,
            authorisation,
            Arc::clone(&directory),
            principals,
            Arc::clone(&holds),
        );
        Self {
            registry,
            queue,
            planning,
            cache_refs,
            objects,
            incoming,
            holds,
            derived,
            log,
            checks,
            runs,
            marks: Arc::new(Unmarked),
            lease,
            max_file_size: DEFAULT_MAX_FILE_SIZE,
            secrets: None,
            directory,
            identity_tokens: None,
        }
    }

    /// These jobs handing a trusted job its repository's secrets from `vault` (ADR 0095). Until
    /// this is called a trusted job is handed none.
    #[must_use]
    pub fn with_secrets(self, vault: JobSecretVault) -> Self {
        Self {
            secrets: Some(vault),
            ..self
        }
    }

    /// These jobs issuing a check's job its identity token as `tokens` says (ADR 0094). Until
    /// this is called none is issued.
    #[must_use]
    pub fn with_identity_tokens(self, tokens: IdentityTokens) -> Self {
        Self {
            identity_tokens: Some(tokens),
            ..self
        }
    }
}

impl JobsService {
    /// The registrations of `caller`'s principal, which are at least one. A caller a bot acts for
    /// is refused before the registry is read: no scope names a runner's calls (ADR 0102).
    async fn registrations(&self, caller: &Caller) -> Result<Vec<Registration>, JobsError> {
        if caller.act().is_some() {
            return Err(JobsError::Acting);
        }
        let registrations = self.registry.of_principal(caller.principal().id()).await?;
        if registrations.is_empty() {
            Err(JobsError::NotRegistered)
        } else {
            Ok(registrations)
        }
    }

    /// The registrations of `caller`'s principal a claim by `runner` takes jobs for: those whose
    /// pool takes its isolation. Records its instance as heard from.
    async fn claimants(
        &self,
        caller: &Caller,
        runner: &RunnerStatement,
        now: i64,
    ) -> Result<Vec<RegistrationId>, JobsError> {
        let mut registrations = self.registrations(caller).await?;
        registrations.retain(|found| runner.isolation >= found.pool.rules.least_isolation);
        if registrations.is_empty() {
            return Err(JobsError::BelowIsolation(runner.isolation));
        }
        let registrations = ids(&registrations);
        if let Some(instance) = &runner.instance {
            self.queue.attend(&registrations, instance, now).await?;
        }
        Ok(registrations)
    }

    /// Acts on time having passed to `now`, for the checks' jobs and for the runs.
    async fn expire(&self, now: i64) -> Result<(), JobsError> {
        self.checks.expire(now).await?;
        Ok(self.queue.expire_runs(now).await?)
    }
}

/// `path` below `prefix`.
fn joined(prefix: &Prefix, path: &Path) -> Result<Path, PathError> {
    let mut components = prefix.components().to_vec();
    components.extend_from_slice(path.components());
    Path::new(components)
}

/// `path` relative to `prefix`; `None` where `prefix` does not cover it, or is the path itself.
pub(crate) fn relative(prefix: &Prefix, path: &Path) -> Option<Path> {
    let rest = path.components().strip_prefix(prefix.components())?;
    Path::new(rest.to_vec()).ok()
}

/// The files of `produced` that `prefixes` cover, by path.
pub(crate) fn covered(produced: &[ProducedFile], prefixes: &[Prefix]) -> BTreeMap<Path, File> {
    produced
        .iter()
        .filter(|file| prefixes.iter().any(|prefix| prefix.covers(&file.path)))
        .map(|file| (file.path.clone(), file.file))
        .collect()
}

/// Every file of the output or cache tree at `root`, a blob in the object store, by its path from
/// the root.
pub(crate) async fn walk_tree<E>(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    root: Address,
) -> Result<BTreeMap<Path, File>, E>
where
    E: From<ObjectStoreError> + From<DecodeError> + From<PathError>,
{
    walk_files(
        root,
        |address| async move {
            if address == empty_output_tree() {
                Ok(Tree::default())
            } else {
                Ok(Tree::decode(&objects.get(repository, address).await?)?)
            }
        },
        E::from,
        None,
    )
    .await
}

/// Stores the tree of `files`, and the trees below it, and returns its address.
pub(crate) async fn store_tree(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    files: BTreeMap<Path, File>,
) -> Result<Address, JobsError> {
    let changes = files
        .into_iter()
        .map(|(path, file)| (path, Change::File(file)))
        .collect();
    let derived = derive(&Tree::default(), &changes, &BTreeMap::new())?;
    for tree in derived.trees.values() {
        objects.put(repository, tree.encode()?).await?;
    }
    Ok(derived.root)
}

/// The contents of `files` and each of their chunks: what a job sent them may name without holding
/// it (ADR 0113). Only the chunk lists are read; nothing is asked of any other object.
pub(crate) async fn sent(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    files: impl IntoIterator<Item = File>,
) -> Result<BTreeSet<Address>, ObjectStoreError> {
    let mut sent = BTreeSet::new();
    for file in files {
        sent.insert(file.content);
        sent.extend(chunk_addresses(objects, repository, file).await?);
    }
    Ok(sent)
}

/// `file` at `path`, with its size and grants to download it.
pub(crate) async fn claimed_file(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    path: Path,
    file: File,
) -> Result<ClaimedFile, ObjectStoreError> {
    Ok(ClaimedFile {
        path,
        kind: file.kind,
        chunked: file.chunked,
        address: file.content,
        size: stored_file::size(objects, repository, file).await?,
        download: objects
            .download_grant(repository, file.content, Holder::Job)
            .await?,
        chunks: chunk_downloads(objects, repository, file, Holder::Job).await?,
    })
}

impl JobsService {
    /// The ports uploads are granted and accepted through.
    fn uploads(&self) -> UploadPorts {
        UploadPorts {
            incoming: Arc::clone(&self.incoming),
            objects: Arc::clone(&self.objects),
            marks: Arc::clone(&self.marks),
            holds: Arc::clone(&self.holds),
        }
    }

    /// What `job` of `repository` is told of each of `files`, in their order and once each:
    /// what it was sent, `sent`, or holds is not granted again, and is held from now, so that it
    /// may be reported after a cache ref moves away from it; every other is granted an upload of
    /// its own for a job to send (ADR 0113).
    async fn grants(
        &self,
        repository: RepositoryId,
        job: JobId,
        sent: &BTreeSet<Address>,
        files: Vec<Upload>,
        now: i64,
    ) -> Result<Vec<UploadAnswer>, JobsError> {
        Ok(grant_uploads(
            &self.uploads(),
            repository,
            &HeldBy::Job(job),
            sent,
            Holder::Job,
            &files,
            self.max_file_size,
            now,
        )
        .await?)
    }

    /// The repository of `job`, which `token` speaks for at `now`.
    async fn repository_of(
        &self,
        job: JobId,
        token: &JobToken,
        now: i64,
    ) -> Result<RepositoryId, JobsError> {
        let claim = self.authorised(job, token, now).await?;
        Ok(match claim.kind {
            JobKind::Check { .. } => self.queue.running(job, &[claim.runner]).await?.repository,
            JobKind::Run => {
                self.queue
                    .run(RunId::new(job.value()))
                    .await?
                    .request
                    .repository
            }
        })
    }

    /// The repository of `job`, which `token` speaks for at `now`, and what the job was sent.
    async fn sent_to(
        &self,
        job: JobId,
        token: &JobToken,
        now: i64,
    ) -> Result<(RepositoryId, BTreeSet<Address>), JobsError> {
        let claim = self.authorised(job, token, now).await?;
        Ok(match claim.kind {
            JobKind::Check { .. } => {
                let held = self.queue.running(job, &[claim.runner]).await?;
                (held.repository, self.sent(&held).await?)
            }
            JobKind::Run => {
                let run = self.queue.run(RunId::new(job.value())).await?;
                (run.request.repository, self.runs.sent(&run).await?)
            }
        })
    }

    /// What `held`, a running check's job, was sent: the files it is granted, and each chunk of
    /// them.
    async fn sent(&self, held: &Job) -> Result<BTreeSet<Address>, JobsError> {
        let granted = self.granted(held).await?;
        Ok(sent(&*self.objects, held.repository, granted.into_values()).await?)
    }

    /// Ends `held`, a running check's job, with `result` and the files it left.
    async fn end(
        &self,
        held: Job,
        runners: &[RegistrationId],
        result: JobResult,
        produced: Produced,
        reporter: Reporter,
        now: i64,
    ) -> Result<(), JobsError> {
        let result = JobResult {
            output: output_tail(&result.output),
            ..result
        };
        let passed = result.outcome == Outcome::Passed;
        let output_tree = if passed {
            let outputs = covered(&produced.outputs, &held.output_prefixes());
            store_tree(&*self.objects, held.repository, outputs).await?
        } else {
            empty_output_tree()
        };
        let ended = self
            .queue
            .complete(held.id, runners, result, output_tree, reporter)
            .await?;
        if passed {
            let caches = covered(&produced.caches, &held.cache_prefixes());
            self.advance_caches(&ended, &caches).await?;
        }
        Ok(self.checks.settle(&ended, now).await?)
    }

    /// The claim of `job` that `token` speaks for at `now`.
    async fn authorised(
        &self,
        job: JobId,
        token: &JobToken,
        now: i64,
    ) -> Result<TokenClaim, JobsError> {
        match self.queue.token_claim(job, now).await? {
            Some(claim) if claim.token.matches(&token.hash()) => Ok(claim),
            Some(_) | None => Err(JobsError::TokenRefused),
        }
    }

    /// The files `job` is granted, by path from the repository root.
    async fn granted(&self, job: &Job) -> Result<BTreeMap<Path, File>, JobsError> {
        let mut granted = BTreeMap::new();
        let jobs = self
            .planning
            .of_changeset(job.repository, job.changeset)
            .await?;
        let scope = scope_of(job, &jobs);
        let caches = job.check.caches.iter().zip(job.cache_prefixes());
        for (declared, prefix) in caches {
            let key = CacheKey {
                check: job.check.id(),
                scope: scope.clone(),
                path: declared.clone(),
            };
            // A cache another definition of the check left counts as absent (ADR 0112).
            let Some(cache) = self
                .cache_refs
                .cache_ref(job.repository, &key)
                .await?
                .filter(|cache| cache.serves(&job.check))
            else {
                continue;
            };
            for (path, file) in
                walk_tree::<JobsError>(&*self.objects, job.repository, cache.tree).await?
            {
                granted.insert(joined(&prefix, &path)?, file);
            }
        }
        let root = self.derived.root(job.repository, job.changeset).await?;
        // A claimed job's needs have passed, so it is ready; a job that is not grants only its
        // caches.
        let files = Files::Landed {
            derived: &*self.derived,
            repository: job.repository,
            root,
        };
        if let Resolved::Ready(dependencies) =
            resolve(&files, &job.check, Needs::of(&job.check, &jobs)).await?
        {
            for (_, output) in dependencies.needed {
                granted
                    .extend(walk_tree::<JobsError>(&*self.objects, job.repository, output).await?);
            }
            granted.extend(dependencies.inputs);
        }
        Ok(granted)
    }

    /// The files `job` is granted, each with a grant to download it.
    async fn files(&self, job: &Job) -> Result<Vec<ClaimedFile>, JobsError> {
        let mut files = Vec::new();
        for (path, file) in self.granted(job).await? {
            files.push(claimed_file(&*self.objects, job.repository, path, file).await?);
        }
        Ok(files)
    }

    /// Whether every file of `produced` may enter a tree, its content in the object store and
    /// one that `held` holds by an accepted upload or was sent (ADR 0113).
    async fn stored(&self, held: &Job, produced: &Produced) -> Result<bool, JobsError> {
        // A runner's report names no file, and is answered without reading what the job was sent.
        if produced.outputs.is_empty() && produced.caches.is_empty() {
            return Ok(true);
        }
        let files = produced
            .outputs
            .iter()
            .chain(&produced.caches)
            .map(|file| (&file.path, file.file));
        let nameable = Nameable {
            holds: &*self.holds,
            held_by: HeldBy::Job(held.id),
            readable: self.sent(held).await?,
        };
        Ok(first_defect(
            &*self.objects,
            &*self.marks,
            held.repository,
            files,
            self.max_file_size,
            &nameable,
        )
        .await?
        .is_none())
    }

    /// Points each cache ref of `job` at the tree `job` left in its cache path, where `job`'s
    /// changeset is later than the one the ref records. Where a ref moves between the read and
    /// the compare-and-swap, decides again over where it moved.
    async fn advance_caches(
        &self,
        job: &Job,
        caches: &BTreeMap<Path, File>,
    ) -> Result<(), JobsError> {
        let jobs = self
            .planning
            .of_changeset(job.repository, job.changeset)
            .await?;
        let scope = scope_of(job, &jobs);
        let declared = job.check.caches.iter().zip(job.cache_prefixes());
        for (path, prefix) in declared {
            let files = caches
                .iter()
                .filter_map(|(file, content)| Some((relative(&prefix, file)?, *content)))
                .collect();
            let tree = store_tree(&*self.objects, job.repository, files).await?;
            advance::<JobsError>(
                AdvancePorts {
                    refs: &*self.cache_refs,
                    log: &*self.log,
                    derived: &*self.derived,
                },
                job.repository,
                &CacheKey {
                    check: job.check.id(),
                    scope: scope.clone(),
                    path: path.clone(),
                },
                job.changeset,
                tree,
                job.check.declared_digest(),
            )
            .await?;
        }
        Ok(())
    }
}

/// The scope of `job`'s check, which spans the checks of `jobs`, those of its changeset, that it
/// needs (ADR 0112).
fn scope_of(job: &Job, jobs: &[Job]) -> CheckScope {
    let definitions: Vec<CheckDefinition> = jobs.iter().map(|other| other.check.clone()).collect();
    CheckScope::of(&job.check, &definitions)
}

/// A new job token.
fn job_token() -> Result<JobToken, JobsError> {
    let mut bytes = [0; JOB_TOKEN_BYTES];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| JobsError::Entropy)?;
    Ok(JobToken::from_random(bytes))
}

fn ids(registrations: &[Registration]) -> Vec<RegistrationId> {
    registrations
        .iter()
        .map(|registration| registration.id)
        .collect()
}

#[async_trait::async_trait]
impl Jobs for JobsService {
    async fn claim_as(
        &self,
        caller: &Caller,
        runner: &RunnerStatement,
        now: i64,
    ) -> Result<Option<Claimed>, JobsError> {
        let registrations = self.claimants(caller, runner, now).await?;
        self.expire(now).await?;
        let token = job_token()?;
        let Some(job) = self
            .queue
            .claim(&registrations, runner, now, self.lease, token.hash())
            .await?
        else {
            return Ok(None);
        };
        let files = self.files(&job).await?;
        Ok(Some(Claimed { job, token, files }))
    }

    async fn claim_run_as(
        &self,
        caller: &Caller,
        runner: &RunnerStatement,
        now: i64,
    ) -> Result<Option<ClaimedRun>, JobsError> {
        let registrations = self.claimants(caller, runner, now).await?;
        self.expire(now).await?;
        self.runs
            .claim(&registrations, runner, job_token()?, now, self.lease)
            .await
    }

    async fn heartbeat(
        &self,
        caller: &Caller,
        job: JobId,
        now: i64,
    ) -> Result<Heartbeat, JobsError> {
        let registrations = self.registrations(caller).await?;
        self.expire(now).await?;
        let runners = ids(&registrations);
        match self
            .queue
            .heartbeat_run(RunId::new(job.value()), &runners, now, self.lease)
            .await
        {
            Err(JobQueueError::NotFound(_)) => {
                let answer = self.queue.heartbeat(job, &runners, now, self.lease).await?;
                self.queue.touch(job, &runners, now).await?;
                Ok(answer)
            }
            answer => {
                let answer = answer?;
                self.queue.touch(job, &runners, now).await?;
                Ok(answer)
            }
        }
    }

    async fn report(
        &self,
        caller: &Caller,
        job: JobId,
        result: JobResult,
        produced: Produced,
        now: i64,
    ) -> Result<(), JobsError> {
        let registrations = self.registrations(caller).await?;
        self.expire(now).await?;
        let runners = ids(&registrations);
        let held = match self.queue.running(job, &runners).await {
            Err(JobQueueError::NotFound(_))
                if self
                    .queue
                    .held_run(RunId::new(job.value()), &runners)
                    .await
                    .is_ok() =>
            {
                return Err(JobsError::WrongKind(job));
            }
            held => held?,
        };
        let mut result = result;
        if result.outcome == Outcome::Passed && !self.stored(&held, &produced).await? {
            result.outcome = Outcome::Failed;
            result.output.extend_from_slice(
                b"\ncodehub: a file the check left was not uploaded, so the check failed\n",
            );
        }
        self.end(held, &runners, result, produced, Reporter::Runner, now)
            .await
    }

    async fn release(&self, caller: &Caller, job: JobId, now: i64) -> Result<(), JobsError> {
        let registrations = self.registrations(caller).await?;
        self.expire(now).await?;
        Ok(self.queue.release(job, &ids(&registrations), now).await?)
    }

    async fn held(
        &self,
        caller: &Caller,
        jobs: Vec<JobId>,
        now: i64,
    ) -> Result<Vec<JobId>, JobsError> {
        let registrations = self.registrations(caller).await?;
        self.expire(now).await?;
        let organisations: Vec<_> = registrations
            .into_iter()
            .map(|registration| registration.organisation)
            .collect();
        Ok(self.queue.held_among(&jobs, &organisations).await?)
    }

    async fn report_run(
        &self,
        caller: &Caller,
        run: RunId,
        report: RunReport,
        now: i64,
    ) -> Result<(), JobsError> {
        let registrations = self.registrations(caller).await?;
        self.expire(now).await?;
        let runners = ids(&registrations);
        let job = JobId::new(run.value());
        let held = match self.queue.held_run(run, &runners).await {
            Err(JobQueueError::NotFound(_)) if self.queue.running(job, &runners).await.is_ok() => {
                return Err(JobsError::WrongKind(job));
            }
            held => held?,
        };
        self.runs
            .report(&runners, held, report, now, self.lease)
            .await
    }
}

#[async_trait::async_trait]
impl JobApi for JobsService {
    async fn describe(
        &self,
        job: JobId,
        token: &JobToken,
        now: i64,
    ) -> Result<Description, JobsError> {
        let claim = self.authorised(job, token, now).await?;
        let runners = [claim.runner];
        match claim.kind {
            JobKind::Check { .. } => {
                let job = self.queue.running(job, &runners).await?;
                let files = self.files(&job).await?;
                Ok(Description::Check {
                    job: Box::new(job),
                    files,
                })
            }
            JobKind::Run => {
                let run = self.queue.run(RunId::new(job.value())).await?;
                let (files, caches) = self.runs.files(&run).await?;
                Ok(Description::Run {
                    run: Box::new(run),
                    files,
                    caches,
                })
            }
        }
    }

    async fn grant_uploads(
        &self,
        job: JobId,
        token: &JobToken,
        files: Vec<Upload>,
        now: i64,
    ) -> Result<Vec<UploadAnswer>, JobsError> {
        let (repository, sent) = self.sent_to(job, token, now).await?;
        self.grants(repository, job, &sent, files, now).await
    }

    async fn authorise(&self, job: JobId, token: &JobToken, now: i64) -> Result<(), JobsError> {
        self.authorised(job, token, now).await.map(|_| ())
    }

    async fn register_file(
        &self,
        job: JobId,
        token: &JobToken,
        file: Registering,
        now: i64,
    ) -> Result<(RegisteredFileId, Registered), JobsError> {
        let (repository, sent) = self.sent_to(job, token, now).await?;
        Ok(register(
            &self.uploads(),
            repository,
            &HeldBy::Job(job),
            &sent,
            file,
            self.max_file_size,
            now,
        )
        .await?)
    }

    async fn registered_file(
        &self,
        job: JobId,
        token: &JobToken,
        id: RegisteredFileId,
        now: i64,
    ) -> Result<Option<Registered>, JobsError> {
        let repository = self.repository_of(job, token, now).await?;
        let holder = |held_by: &HeldBy| *held_by == HeldBy::Job(job);
        Ok(registered(&self.uploads(), repository, holder, id).await?)
    }

    async fn accept_uploads(
        &self,
        job: JobId,
        token: &JobToken,
        uploads: Vec<UploadId>,
        now: i64,
    ) -> Result<Vec<(UploadId, Acceptance)>, JobsError> {
        let repository = self.repository_of(job, token, now).await?;
        Ok(accept(
            &self.uploads(),
            repository,
            &HeldBy::Job(job),
            &uploads,
            now,
        )
        .await?)
    }

    async fn report_job(
        &self,
        job: JobId,
        token: &JobToken,
        report: AgentReport,
        now: i64,
    ) -> Result<(), JobsError> {
        let claim = self.authorised(job, token, now).await?;
        let runners = [claim.runner];
        let reporter = Reporter::Job(claim.token);
        match (claim.kind, report) {
            (
                JobKind::Check { .. },
                AgentReport::Check {
                    end,
                    output,
                    produced,
                },
            ) => {
                let held = self.queue.running(job, &runners).await?;
                if !self.stored(&held, &produced).await? {
                    return Err(JobsError::Unstored);
                }
                let result = check_result(end, output);
                match self
                    .end(held, &runners, result, produced, reporter, now)
                    .await
                {
                    // Another report, a cancellation or a release came first.
                    Err(JobsError::Queue(JobQueueError::NotFound(_))) => {
                        Err(JobsError::TokenRefused)
                    }
                    ended => ended,
                }
            }
            (
                JobKind::Run,
                AgentReport::Run {
                    end,
                    stdout,
                    stderr,
                    objects,
                    produced,
                    changes,
                    refused,
                },
            ) => {
                let held = self.queue.run(RunId::new(job.value())).await?;
                let (outcome, exit_code) = run_end(end);
                let report = RunReport {
                    outcome,
                    exit_code,
                    stdout,
                    stderr,
                    objects,
                    outputs: produced.outputs,
                    caches: produced.caches,
                    changes,
                    refused,
                };
                self.runs
                    .report_by_job(&runners, held, report, reporter, now, self.lease)
                    .await
            }
            (JobKind::Check { .. }, AgentReport::Run { .. })
            | (JobKind::Run, AgentReport::Check { .. }) => Err(JobsError::WrongKind(job)),
        }
    }

    async fn secrets(
        &self,
        job: JobId,
        token: &JobToken,
        now: i64,
    ) -> Result<Vec<(SecretName, SecretValue)>, JobsError> {
        let claim = self.authorised(job, token, now).await?;
        // A check's job runs against a changeset landed on `main`, so it is trusted; a run's job
        // runs against a workspace, which has not landed (ADR 0095).
        let repository = match claim.kind {
            JobKind::Check { .. } => self.queue.running(job, &[claim.runner]).await?.repository,
            JobKind::Run => return Err(JobsError::Untrusted(job)),
        };
        let Some(vault) = &self.secrets else {
            return Ok(Vec::new());
        };
        let sealed = vault
            .store
            .sealed(repository)
            .await
            .map_err(|error| JobsError::Secrets(error.to_string()))?;
        if sealed.is_empty() {
            return Ok(Vec::new());
        }
        let sealer = vault.sealer.as_ref().ok_or_else(|| {
            JobsError::Secrets("no key to open job secrets with is configured".to_owned())
        })?;
        let mut opened = Vec::with_capacity(sealed.len());
        for (name, sealed) in sealed {
            let value = sealer
                .open(repository, &name, &sealed)
                .await
                .map_err(|error| JobsError::Secrets(format!("secret {name}: {error}")))?;
            opened.push((name, value));
        }
        Ok(opened)
    }

    async fn identity_token(
        &self,
        job: JobId,
        token: &JobToken,
        now: i64,
    ) -> Result<String, JobsError> {
        let claim = self.authorised(job, token, now).await?;
        let Some(tokens) = &self.identity_tokens else {
            return Err(JobsError::NoIdentityTokens);
        };
        let attempt = match claim.kind {
            JobKind::Check { attempt } => attempt,
            JobKind::Run => return Err(JobsError::NotACheck(job)),
        };
        let held = self.queue.running(job, &[claim.runner]).await?;
        let check = held.check.id();
        // Its `check` and `sub` would be the same as those of a check in another folder whose
        // name differs only in the bytes that are not UTF-8.
        if !check.is_text() {
            return Err(JobsError::FolderNotText(job));
        }
        let Some((organisation, repository)) = self
            .directory
            .names_of(held.repository)
            .await
            .map_err(AccessError::from)?
        else {
            return Err(AccessError::RepositoryNotFound(held.repository).into());
        };
        let claims = IdentityClaims {
            audience: tokens.audience.clone(),
            organisation,
            repository,
            repository_id: held.repository,
            reference: CHECKED_REF.to_owned(),
            check,
            job,
            // A job a runner claimed before claims were counted shows none; that claim was its
            // first that counts.
            attempt: attempt.max(1),
            // A check's job runs a changeset landed on `main`, which is what makes a job trusted.
            trusted: true,
            issued_at: now,
            expires_at: now.saturating_add(i64::from(tokens.lifetime)),
        };
        tokens
            .issuance
            .issue(&claims)
            .await
            .map_err(|error| JobsError::IdentityToken(error.to_string()))
    }
}

/// What a check's job ended as: passed where its command exited with 0. A command a signal ended
/// exited with 128 plus its number, as a run's does (ADR 0129).
fn check_result(end: End, output: Vec<u8>) -> JobResult {
    let (outcome, exit_code) = match end {
        End::Exited(0) => (Outcome::Passed, Some(0)),
        End::Exited(code) => (Outcome::Failed, Some(code)),
        End::Signalled(signal) => (Outcome::Failed, Some(128 + i32::from(signal))),
        End::NotStarted => (Outcome::Failed, None),
    };
    JobResult {
        outcome,
        exit_code,
        output,
    }
}

/// How a run's command ended: one a signal ended exited with 128 plus its number (ADR 0051).
fn run_end(end: End) -> (RunOutcome, Option<i32>) {
    match end {
        End::Exited(code) => (RunOutcome::Exited, Some(code)),
        End::Signalled(signal) => (RunOutcome::Exited, Some(128 + i32::from(signal))),
        End::NotStarted => (RunOutcome::ExecutorFailed, None),
    }
}
