//! The checks driving port, served by the job queue, the check planning, the changeset log, the
//! repository directory and the authorisation decision it is given.
//!
//! The other checks use cases are declared below it.

pub mod cache_refs;
pub mod check_follower;
pub mod check_statements;
pub mod first_parent;
pub mod jobs;
pub mod last_green;
pub mod plan;
pub mod post_land_checks;
mod run_jobs;
pub mod runners;
pub mod runs;
pub mod secrets;
pub mod tree_checks;
pub(crate) mod visibility;

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::domain::checks::job::{Job, JobId};
use crate::domain::checks::summary::ChecksSummary;
use crate::domain::ledger::proposal::ProposalName;
use crate::domain::organisation::name::DraftName;
use crate::domain::organisation::principal::Caller;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::path::{Path, Prefix};
use crate::domain::workspaces::draft::DraftId;
use crate::port::driven::checks::check_definitions::CheckDefinitions;
use crate::port::driven::checks::check_planning::CheckPlanning;
use crate::port::driven::checks::check_positions::CheckPositions;
use crate::port::driven::checks::job_queue::JobQueue;
use crate::port::driven::checks::owed_checks::OwedChecks;
use crate::port::driven::index::derived_data::DerivedData;
use crate::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use crate::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, Resource,
};
use crate::port::driven::organisation::membership::Access;
use crate::port::driven::organisation::repository_directory::RepositoryDirectory;
use crate::port::driven::store::object_store::ObjectStore;
use crate::port::driven::workspaces::draft_store::DraftStore;
use crate::port::driving::checks::{ChangesetChecks, Checks, ChecksError, Plan, PlanError};
use crate::port::driving::workspaces::source_control::LandError;
use crate::use_case::checks::check_follower::arrived;
use crate::use_case::checks::plan::{PlanPorts, plan, plan_of};
use crate::use_case::checks::post_land_checks::PostLandChecks;
use crate::use_case::checks::tree_checks::tree_files;
use crate::use_case::checks::visibility::{
    Reader, declaring_file, holds_whole, visible_jobs, visible_plan, withhold_unread,
};
use crate::use_case::discarding_objects::DiscardingObjects;
use crate::use_case::index::browsing::Readable;
use crate::use_case::organisation::{readable_repository, require, require_paths};

/// The driven ports the checks are built over.
pub struct ChecksAdapters {
    /// Holds the jobs, which an administrator cancels.
    pub queue: Arc<dyn JobQueue>,
    /// Plans the checks, whose jobs it lists and whose cache it answers.
    pub planning: Arc<dyn CheckPlanning>,
    /// Stores changesets and `last-green`.
    pub log: Arc<dyn ChangesetLog>,
    /// Finds a repository's organisation.
    pub directory: Arc<dyn RepositoryDirectory>,
    /// Says what callers may do.
    pub authorisation: Arc<dyn AuthorisationDecision>,
    /// Stores blobs.
    pub objects: Arc<dyn ObjectStore>,
    /// Stores derived data.
    pub derived: Arc<dyn DerivedData>,
    /// Reads the check definitions.
    pub definitions: Arc<dyn CheckDefinitions>,
    /// Stores drafts.
    pub drafts: Arc<dyn DraftStore>,
    /// Says how far along `main` the checks are planned.
    pub positions: Arc<dyn CheckPositions>,
    /// The checks landings owe, which say where a repository without a position is planned from.
    pub owed: Arc<dyn OwedChecks>,
}

/// A repository's checks over the driven ports the composition site passes to it. A blocking job
/// that times out where the checks are read has its changeset reverted.
pub struct ChecksService {
    queue: Arc<dyn JobQueue>,
    planning: Arc<dyn CheckPlanning>,
    log: Arc<dyn ChangesetLog>,
    directory: Arc<dyn RepositoryDirectory>,
    authorisation: Arc<dyn AuthorisationDecision>,
    objects: Arc<dyn ObjectStore>,
    derived: Arc<dyn DerivedData>,
    definitions: Arc<dyn CheckDefinitions>,
    drafts: Arc<dyn DraftStore>,
    positions: Arc<dyn CheckPositions>,
    owed: Arc<dyn OwedChecks>,
    checks: Arc<PostLandChecks>,
}

impl ChecksService {
    fn plan_ports(&self) -> PlanPorts {
        PlanPorts {
            planning: Arc::clone(&self.planning),
            log: Arc::clone(&self.log),
            objects: Arc::clone(&self.objects),
            derived: Arc::clone(&self.derived),
            definitions: Arc::clone(&self.definitions),
            drafts: Arc::clone(&self.drafts),
        }
    }

    /// The plan `made` as `reader` is shown it, or why none was made.
    async fn shown_plan(
        &self,
        reader: &Reader<'_>,
        repository: RepositoryId,
        made: Result<Plan, PlanError>,
    ) -> Result<Plan, ChecksError> {
        let file = self.definitions.file();
        // A check file that cannot be read is named only to who may read it.
        let made = match made {
            Err(PlanError::Definitions {
                file: named,
                reason,
            }) => {
                let shown = match named.parse::<Path>() {
                    Ok(path) => reader.read([path.clone()], [], None).await?.path(&path),
                    Err(_) => false,
                };
                return Err(if shown {
                    PlanError::Definitions {
                        file: named,
                        reason,
                    }
                } else {
                    PlanError::HiddenDefinitions
                }
                .into());
            }
            Err(PlanError::Rebase(LandError::Conflicts(conflicts))) => {
                return Err(PlanError::Rebase(reader.conflicts(conflicts).await?).into());
            }
            made => made?,
        };
        let fixed: Vec<Prefix> = made
            .checks
            .iter()
            .flat_map(|planned| {
                planned
                    .inputs
                    .iter()
                    .map(move |pattern| pattern.fixed_part(&planned.check.folder))
            })
            .collect();
        let everything = if holds_whole(fixed.iter())
            && let Some(main) = self.log.read_ref(repository, Ref::Main).await?
        {
            let root = self.derived.root(repository, main).await?;
            Some(
                tree_files(&*self.derived, repository, root)
                    .await?
                    .into_keys()
                    .collect(),
            )
        } else {
            None
        };
        Ok(visible_plan(reader, file, made, everything.as_ref()).await?)
    }

    /// Checks over `adapters`, with the timeouts and reverts of `checks`.
    pub fn new(adapters: ChecksAdapters, checks: Arc<PostLandChecks>) -> Self {
        let ChecksAdapters {
            queue,
            planning,
            log,
            directory,
            authorisation,
            objects,
            derived,
            definitions,
            drafts,
            positions,
            owed,
        } = adapters;
        Self {
            queue,
            planning,
            log,
            directory,
            authorisation,
            objects,
            derived,
            definitions,
            drafts,
            positions,
            owed,
            checks,
        }
    }
}

impl ChecksService {
    /// Whether the checks of `changeset` are still to be queued.
    async fn unplanned(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<bool, ChecksError> {
        // The position is read before `main`: the other way round a position that moved between
        // the two would be past the `main` read, and would read as not on it.
        let planned = self.positions.planned(repository).await?;
        let Some(main) = self.log.read_ref(repository, Ref::Main).await? else {
            return Ok(false);
        };
        if planned == Some(main) {
            return Ok(false);
        }
        let arrived =
            arrived::<ChecksError>(&*self.log, &*self.owed, repository, planned, main).await?;
        Ok(arrived.changesets.contains(&changeset))
    }
}

#[async_trait::async_trait]
impl Checks for ChecksService {
    async fn checks_of(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        changeset: Address,
        now: i64,
    ) -> Result<ChangesetChecks, ChecksError> {
        readable_repository(&*self.directory, &*self.authorisation, caller, repository).await?;
        // Read before the jobs, which are queued before the position passes their changeset: an
        // answer that says planned lists all of them.
        let planned = !self.unplanned(repository, changeset).await?;
        let jobs = self.jobs_of(caller, repository, changeset, now).await?;
        Ok(ChangesetChecks { planned, jobs })
    }

    async fn jobs_of(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        changeset: Address,
        now: i64,
    ) -> Result<Vec<Job>, ChecksError> {
        let (organisation, name) =
            readable_repository(&*self.directory, &*self.authorisation, caller, repository).await?;
        self.checks.expire(now).await?;
        let jobs = self.planning.of_changeset(repository, changeset).await?;
        let reader = Reader::new(
            &*self.authorisation,
            caller,
            &organisation,
            &name,
            repository,
        );
        let fixed: Vec<Prefix> = jobs
            .iter()
            .flat_map(|job| {
                job.check
                    .inputs
                    .iter()
                    .map(move |pattern| pattern.fixed_part(&job.check.folder))
            })
            .collect();
        let everything = if holds_whole(fixed.iter()) {
            let root = self.derived.root(repository, changeset).await?;
            Some(
                tree_files(&*self.derived, repository, root)
                    .await?
                    .into_keys()
                    .collect(),
            )
        } else {
            None
        };
        Ok(visible_jobs(&reader, self.definitions.file(), jobs, everything.as_ref()).await?)
    }

    async fn summaries(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        changesets: &[Address],
        now: i64,
    ) -> Result<Vec<ChecksSummary>, ChecksError> {
        let (organisation, name) =
            readable_repository(&*self.directory, &*self.authorisation, caller, repository).await?;
        self.checks.expire(now).await?;
        let mut jobs = Vec::with_capacity(changesets.len());
        for changeset in changesets {
            jobs.push(self.planning.of_changeset(repository, *changeset).await?);
        }
        // A summary is of the jobs the caller is shown: those whose declaring file it may read,
        // asked once for every changeset of the page (ADR 0112).
        let file = self.definitions.file();
        let declaring: BTreeSet<Path> = jobs
            .iter()
            .flatten()
            .map(|job| declaring_file(&job.check.folder, file))
            .collect();
        let readable = Reader::new(
            &*self.authorisation,
            caller,
            &organisation,
            &name,
            repository,
        )
        .read(declaring, [], None)
        .await?;
        Ok(jobs
            .into_iter()
            .map(|jobs| {
                let shown: Vec<Job> = jobs
                    .into_iter()
                    .filter(|job| readable.path(&declaring_file(&job.check.folder, file)))
                    .collect();
                ChecksSummary::of(&shown)
            })
            .collect())
    }

    async fn reference(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        name: Ref,
    ) -> Result<Option<Address>, ChecksError> {
        let (organisation, repository_name) =
            readable_repository(&*self.directory, &*self.authorisation, caller, repository).await?;
        if let Ref::FolderLastGreen(folder) = &name {
            require_paths(
                &*self.authorisation,
                caller,
                &organisation,
                &repository_name,
                repository,
                Access::Read,
                [folder],
            )
            .await?;
        }
        Ok(self.log.read_ref(repository, name).await?)
    }

    async fn cancel(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        job: JobId,
    ) -> Result<Job, ChecksError> {
        let (organisation, _) =
            readable_repository(&*self.directory, &*self.authorisation, caller, repository).await?;
        require(
            &*self.authorisation,
            caller,
            Action::AdministerRunners,
            &Resource::Organisation(organisation.clone()),
        )
        .await?;
        let cancelled = self.queue.cancel(&organisation, job).await?;
        self.checks
            .resume(cancelled.repository, cancelled.changeset)
            .await
            .map_err(ChecksError::Revert)?;
        Ok(cancelled)
    }

    async fn plan(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
    ) -> Result<Plan, ChecksError> {
        let (organisation, name) =
            readable_repository(&*self.directory, &*self.authorisation, caller, repository).await?;
        let draft = DraftId {
            principal: caller.principal().id(),
            name: draft.clone(),
        };
        let reader = Reader::new(
            &*self.authorisation,
            caller,
            &organisation,
            &name,
            repository,
        );
        // The plan is a read, so what a merge makes on the way to it is not stored.
        let ports = PlanPorts {
            objects: Arc::new(DiscardingObjects::over(Arc::clone(&self.objects))),
            ..self.plan_ports()
        };
        let made = plan(&ports, repository, &draft).await;
        self.shown_plan(&reader, repository, made).await
    }

    async fn proposal_plan(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        proposal: &ProposalName,
    ) -> Result<Plan, ChecksError> {
        let (organisation, name) =
            readable_repository(&*self.directory, &*self.authorisation, caller, repository).await?;
        let reader = Reader::new(
            &*self.authorisation,
            caller,
            &organisation,
            &name,
            repository,
        );
        let readable = Readable::of(
            &*self.authorisation,
            caller,
            &organisation,
            &name,
            repository,
        )
        .await?;
        let id = self
            .log
            .read_ref(repository, Ref::Proposal(proposal.clone()))
            .await?
            .ok_or_else(|| PlanError::MissingProposal(proposal.clone()))?;
        let mut changeset = self.log.get(repository, id).await?;
        // The plan is of the changes the caller may read and of no other, so what the proposal
        // does elsewhere cannot show in it (ADR 0112).
        let paths = readable
            .filter(changeset.changes.keys().cloned().collect())
            .await?;
        changeset
            .changes
            .retain(|path, _| paths.binary_search(path).is_ok());
        let base = changeset.parents.first().copied();
        // A file the rebase merges is held for this request alone: a plan asked for stores nothing.
        let ports = PlanPorts {
            objects: Arc::new(DiscardingObjects::over(Arc::clone(&self.objects))),
            ..self.plan_ports()
        };
        let made = plan_of(&ports, repository, base, changeset.changes).await;
        let (made, definitions) = match made {
            Ok((made, definitions)) => (Ok(made), definitions),
            Err(error) => (Err(error), Vec::new()),
        };
        let shown = self.shown_plan(&reader, repository, made).await?;
        Ok(match readable {
            Readable::Everything => shown,
            Readable::Paths { .. } => withhold_unread(&reader, shown, &definitions).await?,
        })
    }
}
