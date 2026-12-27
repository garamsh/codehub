//! Repositories held by the in-memory adapters, with drafts staged and landed through the driving
//! ports, over the check definitions a [`Definitions`] names.

use std::sync::Arc;

use adapter_memory::{
    MemoryAuthorisationDecision, MemoryCacheRefs, MemoryChangesetLog, MemoryCheckDefinitions,
    MemoryCheckPlanning, MemoryCheckPositions, MemoryCollectionMarks, MemoryCommits,
    MemoryContentHolds, MemoryDerivedData, MemoryDirectoryChanges, MemoryDirectoryOutbox,
    MemoryDraftStore, MemoryIdentityVerification, MemoryJobQueue, MemoryJobSecrets, MemoryLandings,
    MemoryLedger, MemoryMembership, MemoryObjectStore, MemoryOwedChecks, MemoryPackageIndex,
    MemoryPackageTarballs, MemoryPrincipalDirectory, MemoryReleaseRefs, MemoryRepositoryDirectory,
    MemoryRunnerRegistry,
};
use app::domain::checks::check::CheckDefinition;
use app::domain::checks::run::RunSettings;
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::checks::check_definitions::{CheckDefinitions, CheckFileError};
use app::port::driven::organisation::directory_changes::{ChangeKind, RepositoryChange};
use ledger::port::driven::landings::Landings;
use ledger::port::driven::ledger::Ledger;

use crate::contract::runner_deployment::RunnerDeployment;
use crate::contract::{Deployment, HeldRelay};

/// The check definitions a [`MemoryDeployment`] holds: the adapter, how a fresh one starts, and how
/// it is made to read a file as a given outcome.
///
/// A marker type names them, so that a package can name the adapter of its own technology without
/// this library depending on it.
pub trait Definitions {
    /// The adapter.
    type Adapter: CheckDefinitions + 'static;

    /// A fresh adapter.
    fn start() -> Self::Adapter;

    /// Makes `adapter` read the file content `text` as `outcome`. An adapter that parses the file
    /// format itself ignores `outcome`, so `text` is always in that format and `outcome` is what
    /// it reads as.
    fn teach(
        adapter: &Self::Adapter,
        text: &str,
        outcome: Result<Vec<CheckDefinition>, CheckFileError>,
    );

    /// Makes `adapter` read the run settings `text` as `outcome`, as [`Definitions::teach`] does
    /// for a check file.
    fn teach_run(adapter: &Self::Adapter, text: &str, outcome: Result<RunSettings, CheckFileError>);
}

/// The file the in-memory check definitions read, as the TOML reader names it.
const CHECK_FILE: &str = ".codehub/checks.toml";

/// The file the in-memory run settings are read from, as the TOML reader names it.
const RUN_FILE: &str = ".codehub/run.toml";

/// The in-memory check definitions, which read a file as whatever they are taught.
pub struct Taught;

impl Definitions for Taught {
    type Adapter = MemoryCheckDefinitions;

    fn start() -> MemoryCheckDefinitions {
        MemoryCheckDefinitions::new(CHECK_FILE.parse().unwrap(), RUN_FILE.parse().unwrap())
    }

    fn teach(
        adapter: &MemoryCheckDefinitions,
        text: &str,
        outcome: Result<Vec<CheckDefinition>, CheckFileError>,
    ) {
        adapter.teach(text, outcome);
    }

    fn teach_run(
        adapter: &MemoryCheckDefinitions,
        text: &str,
        outcome: Result<RunSettings, CheckFileError>,
    ) {
        adapter.teach_run(text, outcome);
    }
}

/// The in-memory adapters of one deployment, holding any number of repositories.
pub struct MemoryDeployment<K: Definitions> {
    /// The object store.
    pub objects: Arc<MemoryObjectStore>,
    /// The changeset log.
    pub log: Arc<MemoryChangesetLog>,
    /// The owed checks, over the entries the log's swaps of `main` write.
    pub owed: Arc<MemoryOwedChecks>,
    /// The derived data.
    pub derived: Arc<MemoryDerivedData>,
    /// The commits, which the log and the derived data read.
    pub commits: Arc<MemoryCommits>,
    /// The draft store.
    pub drafts: Arc<MemoryDraftStore>,
    /// The repository directory.
    pub directory: Arc<MemoryRepositoryDirectory>,
    /// The identity verification.
    pub identity: Arc<MemoryIdentityVerification>,
    /// The membership.
    pub membership: Arc<MemoryMembership>,
    /// The authorisation decision, derived from the membership.
    pub authorisation: Arc<MemoryAuthorisationDecision>,
    /// The directory changes reported.
    pub changes: Arc<MemoryDirectoryChanges>,
    /// The directory outbox, over the entries the repository directory writes.
    pub outbox: Arc<MemoryDirectoryOutbox>,
    /// The relay that offers each creation's entry to a receiver refusing it.
    pub delivery: Arc<HeldRelay>,
    /// The runner registry.
    pub registry: Arc<MemoryRunnerRegistry>,
    /// The job queue.
    pub queue: Arc<MemoryJobQueue>,
    /// The positions checks are planned to, over the log's `main`s.
    pub positions: Arc<MemoryCheckPositions>,
    /// The check planning, over the queue's jobs.
    pub planning: Arc<MemoryCheckPlanning>,
    /// The cache refs.
    pub cache_refs: Arc<MemoryCacheRefs>,
    /// The release refs.
    pub releases: Arc<MemoryReleaseRefs>,
    /// The check definitions.
    pub definitions: Arc<K::Adapter>,
    /// The principal directory.
    pub principals: Arc<MemoryPrincipalDirectory>,
    /// The npm registries' rows.
    pub packages: Arc<MemoryPackageIndex>,
    /// The npm registries' tarballs.
    pub tarballs: Arc<MemoryPackageTarballs>,
    /// The collection marks.
    pub marks: Arc<MemoryCollectionMarks>,
    /// The grants and holds of uploads.
    pub holds: Arc<MemoryContentHolds>,
    /// The job secrets.
    pub job_secrets: Arc<MemoryJobSecrets>,
    /// The ledger.
    pub ledger: Arc<MemoryLedger>,
    /// The landings, over the ledger, the log, the membership and the directory.
    pub landings: Arc<MemoryLandings>,
}

impl<K: Definitions> Default for MemoryDeployment<K> {
    fn default() -> Self {
        let membership = MemoryMembership::default();
        let registry = MemoryRunnerRegistry::default();
        let queue = MemoryJobQueue::serving(&registry);
        let directory = MemoryRepositoryDirectory::cancelling(&queue);
        let log = Arc::new(MemoryChangesetLog::default());
        let derived = Arc::new(MemoryDerivedData::default());
        let marks = Arc::new(MemoryCollectionMarks::default());
        let ledger = Arc::new(MemoryLedger::new());
        let landings = MemoryLandings::new(ledger.clone(), log.clone(), &membership, &directory);
        Self {
            objects: Arc::default(),
            owed: Arc::new(log.owed_checks()),
            positions: Arc::new(MemoryCheckPositions::new(Arc::clone(&log))),
            commits: Arc::new(MemoryCommits::new(
                Arc::clone(&log),
                Arc::clone(&derived),
                Arc::clone(&marks),
            )),
            log,
            ledger,
            landings: Arc::new(landings),
            derived,
            drafts: Arc::default(),
            outbox: Arc::new(directory.outbox()),
            delivery: Arc::new(HeldRelay::new(directory.outbox())),
            directory: Arc::new(directory),
            identity: Arc::default(),
            principals: Arc::default(),
            packages: Arc::default(),
            tarballs: Arc::default(),
            marks,
            holds: Arc::default(),
            job_secrets: Arc::default(),
            authorisation: Arc::new(membership.authorisation_decision()),
            changes: Arc::default(),
            registry: Arc::new(registry),
            planning: Arc::new(MemoryCheckPlanning::over(&queue)),
            queue: Arc::new(queue),
            cache_refs: Arc::default(),
            releases: Arc::default(),
            definitions: Arc::new(K::start()),
            membership: Arc::new(membership),
        }
    }
}

impl<K: Definitions> Deployment for MemoryDeployment<K> {
    type Log = MemoryChangesetLog;
    type Owed = MemoryOwedChecks;
    type Positions = MemoryCheckPositions;
    type Derived = MemoryDerivedData;
    type Commits = MemoryCommits;
    type Drafts = MemoryDraftStore;
    type Directory = MemoryRepositoryDirectory;
    type Membership = MemoryMembership;
    type Authorisation = MemoryAuthorisationDecision;
    type Changes = MemoryDirectoryChanges;
    type Outbox = MemoryDirectoryOutbox;
    type Delivery = HeldRelay;
    type Registry = MemoryRunnerRegistry;
    type Queue = MemoryJobQueue;
    type Planning = MemoryCheckPlanning;
    type CacheRefs = MemoryCacheRefs;
    type Releases = MemoryReleaseRefs;
    type Definitions = K::Adapter;
    type Principals = MemoryPrincipalDirectory;
    type Packages = MemoryPackageIndex;
    type Marks = MemoryCollectionMarks;
    type Holds = MemoryContentHolds;
    type Secrets = MemoryJobSecrets;

    async fn start() -> Self {
        Self::default()
    }

    fn objects(&self) -> &Arc<MemoryObjectStore> {
        &self.objects
    }

    fn log(&self) -> &Arc<MemoryChangesetLog> {
        &self.log
    }

    fn owed(&self) -> &Arc<MemoryOwedChecks> {
        &self.owed
    }

    fn derived(&self) -> &Arc<MemoryDerivedData> {
        &self.derived
    }

    fn commits(&self) -> &Arc<MemoryCommits> {
        &self.commits
    }

    fn landings(&self) -> Arc<dyn Landings> {
        self.landings.clone()
    }

    fn ledger(&self) -> Arc<dyn Ledger> {
        self.ledger.clone()
    }

    fn drafts(&self) -> &Arc<MemoryDraftStore> {
        &self.drafts
    }

    fn directory(&self) -> &Arc<MemoryRepositoryDirectory> {
        &self.directory
    }

    fn identity(&self) -> &Arc<MemoryIdentityVerification> {
        &self.identity
    }

    fn principals(&self) -> &Arc<MemoryPrincipalDirectory> {
        &self.principals
    }

    fn packages(&self) -> &Arc<MemoryPackageIndex> {
        &self.packages
    }

    fn tarballs(&self) -> &Arc<MemoryPackageTarballs> {
        &self.tarballs
    }

    fn marks(&self) -> &Arc<MemoryCollectionMarks> {
        &self.marks
    }

    fn holds(&self) -> &Arc<MemoryContentHolds> {
        &self.holds
    }

    async fn forget_file_sha256(&self, repository: RepositoryId) {
        self.holds.forget_file_sha256(repository);
    }

    fn job_secrets(&self) -> &Arc<MemoryJobSecrets> {
        &self.job_secrets
    }

    fn membership(&self) -> &Arc<MemoryMembership> {
        &self.membership
    }

    fn authorisation(&self) -> &Arc<MemoryAuthorisationDecision> {
        &self.authorisation
    }

    fn changes(&self) -> &Arc<MemoryDirectoryChanges> {
        &self.changes
    }

    fn outbox(&self) -> &Arc<MemoryDirectoryOutbox> {
        &self.outbox
    }

    fn delivery(&self) -> &Arc<HeldRelay> {
        &self.delivery
    }

    fn registry(&self) -> &Arc<MemoryRunnerRegistry> {
        &self.registry
    }

    fn queue(&self) -> &Arc<MemoryJobQueue> {
        &self.queue
    }

    fn positions(&self) -> &Arc<MemoryCheckPositions> {
        &self.positions
    }

    fn planning(&self) -> &Arc<MemoryCheckPlanning> {
        &self.planning
    }

    fn cache_refs(&self) -> &Arc<MemoryCacheRefs> {
        &self.cache_refs
    }

    fn releases(&self) -> &Arc<MemoryReleaseRefs> {
        &self.releases
    }

    fn definitions(&self) -> &Arc<K::Adapter> {
        &self.definitions
    }

    async fn write_change(&self, repository: RepositoryId, kind: ChangeKind) -> RepositoryChange {
        self.directory.record_change(repository, kind).unwrap()
    }
}

impl<K: Definitions> RunnerDeployment for MemoryDeployment<K> {
    fn teach(&self, text: &str, outcome: Result<Vec<CheckDefinition>, CheckFileError>) {
        K::teach(&self.definitions, text, outcome);
    }

    fn teach_run(&self, text: &str, outcome: Result<RunSettings, CheckFileError>) {
        K::teach_run(&self.definitions, text, outcome);
    }
}
