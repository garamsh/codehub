//! The contract scenarios that every adapter set of the driven ports must pass, written once
//! against [`Deployment`]; each package that holds an adapter set implements it and lists the
//! scenarios as its tests.

#![expect(
    clippy::missing_panics_doc,
    reason = "every scenario and helper panics as a failed assertion does"
)]

pub mod access;
pub mod actors;
pub mod blame;
pub mod cache_refs;
pub mod changesets;
pub mod check_planning;
pub mod checks;
pub mod collection;
pub mod commits;
pub mod deletion;
pub mod follower;
pub mod history;
pub mod identity_tokens;
pub mod job_api;
pub mod job_queue;
pub mod landing;
pub mod landings;
pub mod large_files;
pub mod ledger;
pub mod listing;
pub mod member_listings;
mod merged;
pub mod npm;
pub mod object_store;
pub mod outbox;
pub mod partial_reader;
pub mod permissions;
pub mod principals;
mod recorded_derived;
pub mod recorded_landing;
pub mod registry_token;
pub mod release_refs;
pub mod reverts;
pub mod runner_deployment;
pub mod runners;
pub mod runs;
pub mod scoping;
pub mod secrets;
pub mod statements;
pub mod uploads;
pub mod workspace;

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;

use adapter_memory::{
    MemoryIdentityVerification, MemoryObjectStore, MemoryPackageTarballs, MemorySecretSealer,
};
use app::domain::checks::check::{CheckId, CheckScope};
use app::domain::checks::job::{CacheKey, JobId};
use app::domain::ledger::changeset::Change;
use app::domain::organisation::actor::{Act, ActEntry};
use app::domain::organisation::credential::{Credential, Presentation};
use app::domain::organisation::delegation::{Delegation, Scope};
use app::domain::organisation::deletion::Retention;
use app::domain::organisation::name::{DraftName, OrganisationName, RepositoryName};
use app::domain::organisation::principal::{Caller, ChangedBy, Identity, PrincipalId};
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::file::{File, FileKind};
use app::domain::store::path::{Path, Prefix};
use app::domain::store::tree::Entry;
use app::domain::store::upload::HeldBy;
use app::domain::workspaces::draft::DraftId;
use app::port::driven::checks::cache_refs::CacheRefs;
use app::port::driven::checks::check_definitions::CheckDefinitions;
use app::port::driven::checks::check_planning::CheckPlanning;
use app::port::driven::checks::check_positions::CheckPositions;
use app::port::driven::checks::job_queue::JobQueue;
use app::port::driven::checks::job_secrets::JobSecrets;
use app::port::driven::checks::owed_checks::OwedChecks;
use app::port::driven::checks::runner_registry::RunnerRegistry;
use app::port::driven::index::derived_data::DerivedData;
use app::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use app::port::driven::ledger::release_refs::ReleaseRefs;
use app::port::driven::organisation::authorisation_decision::{
    AuthorisationDecision, OUTSIDE_LIMIT,
};
use app::port::driven::organisation::directory_changes::{
    ChangeKind, DirectoryChanges, RepositoryChange,
};
use app::port::driven::organisation::directory_outbox::DirectoryOutbox;
use app::port::driven::organisation::membership::Membership;
use app::port::driven::organisation::principal_directory::PrincipalDirectory;
use app::port::driven::organisation::repository_directory::RepositoryDirectory;
use app::port::driven::registry::package_index::PackageIndex;
use app::port::driven::store::collection_marks::CollectionMarks;
use app::port::driven::store::commits::Commits;
use app::port::driven::store::content_holds::ContentHolds;
use app::port::driven::store::content_holds::Registered;
use app::port::driven::store::object_store::ObjectStore;
use app::port::driven::workspaces::draft_store::DraftStore;
use app::port::driving::organisation::authentication::Authentication;
use app::port::driving::organisation::repositories::Repositories;
use app::port::driving::store::file_refusal::DEFAULT_MAX_FILE_SIZE;
use app::port::driving::store::upload::Registering;
use app::port::driving::workspaces::source_control::Landing;
use app::port::driving::workspaces::source_control::{SourceControl, SourceControlError};
use app::use_case::assembly::{Assembly, check_follower};
use app::use_case::checks::check_follower::Pass;
use app::use_case::checks::secrets::JobSecretVault;
use app::use_case::environment::BackgroundEnvironment;
use app::use_case::ledger::landing_attempts::LandingAttempts;
use app::use_case::organisation::administration::Administration;
use app::use_case::organisation::authentication::AuthenticationService;
use app::use_case::organisation::relay::{Delivery, DirectoryRelay};
use app::use_case::organisation::repositories::RepositoriesService;
use app::use_case::registry::packages::{PackagesAdapters, PackagesService};
use app::use_case::store::large_files::{LargeFileNaming, register, registered};
use app::use_case::store::upload::UploadPorts;
use app::use_case::workspaces::expiry::{ExpiryAdapters, WorkspaceExpiry};
use app::use_case::workspaces::source_control::{SourceControlAdapters, SourceControlService};
use chunking::ChunkList;

use self::runner_deployment::LEASE;
use ::ledger::port::driven::landings::Landings;
use ::ledger::port::driven::ledger::Ledger;

/// The URL the deployment's npm registries are reached at.
pub const NPM_URL: &str = "https://codehub.test";

/// The second the deployment's npm registries publish at.
pub const NPM_NOW: i64 = 1_700_000_000;

/// The largest upload the deployment's source control grants.
pub const MAX_UPLOAD_SIZE: u64 = 1024;

/// The SPIFFE IDs the deployment grants each organisation: those below `runner/` of the trust
/// domain `example.org` to `acme`, and no other.
pub const SPIFFE_GRANTS: &str = "spiffe://example.org/runner/=acme";

/// The adapters of one deployment, holding any number of repositories, and the driving ports over
/// them. Object storage and identity verification are in memory in every deployment.
pub trait Deployment: Sized + Send + Sync {
    /// The changeset log.
    type Log: ChangesetLog + 'static;
    /// The owed checks.
    type Owed: OwedChecks + 'static;
    /// The positions checks are planned to.
    type Positions: CheckPositions + 'static;
    /// The derived data.
    type Derived: DerivedData + 'static;
    /// The commits, which the log and the derived data read.
    type Commits: Commits + 'static;
    /// The draft store.
    type Drafts: DraftStore + 'static;
    /// The repository directory.
    type Directory: RepositoryDirectory + 'static;
    /// The organisation membership.
    type Membership: Membership + 'static;
    /// The authorisation decision, over the membership.
    type Authorisation: AuthorisationDecision + 'static;
    /// The directory changes reported.
    type Changes: DirectoryChanges + 'static;
    /// The directory outbox.
    type Outbox: DirectoryOutbox + 'static;
    /// The delivery that follows a repository's creation.
    type Delivery: Delivery + 'static;
    /// The runner registry.
    type Registry: RunnerRegistry + 'static;
    /// The job queue.
    type Queue: JobQueue + 'static;
    /// The check planning, over the job queue's jobs.
    type Planning: CheckPlanning + 'static;
    /// The cache refs.
    type CacheRefs: CacheRefs + 'static;
    /// The release refs.
    type Releases: ReleaseRefs + 'static;
    /// The check definitions.
    type Definitions: CheckDefinitions + 'static;
    /// The principal directory.
    type Principals: PrincipalDirectory + 'static;
    /// The npm registries' rows.
    type Packages: PackageIndex + 'static;
    /// The collection marks.
    type Marks: CollectionMarks + 'static;
    /// The grants and holds of uploads.
    type Holds: ContentHolds + 'static;
    /// The job secrets.
    type Secrets: JobSecrets + 'static;

    /// A deployment of its own, with no repository.
    fn start() -> impl Future<Output = Self> + Send;

    /// The object store.
    fn objects(&self) -> &Arc<MemoryObjectStore>;
    /// The changeset log.
    fn log(&self) -> &Arc<Self::Log>;
    /// The owed checks, over the entries the log's swaps of `main` write.
    fn owed(&self) -> &Arc<Self::Owed>;
    /// The positions checks are planned to, over the log's `main`s.
    fn positions(&self) -> &Arc<Self::Positions>;
    /// The derived data.
    fn derived(&self) -> &Arc<Self::Derived>;
    /// The commits.
    fn commits(&self) -> &Arc<Self::Commits>;
    /// The landings, which move the log's `main`.
    fn landings(&self) -> Arc<dyn Landings>;
    /// The ledger they are recorded in.
    fn ledger(&self) -> Arc<dyn Ledger>;
    /// The draft store.
    fn drafts(&self) -> &Arc<Self::Drafts>;
    /// The repository directory.
    fn directory(&self) -> &Arc<Self::Directory>;
    /// The identity verification.
    fn identity(&self) -> &Arc<MemoryIdentityVerification>;
    /// The membership.
    fn membership(&self) -> &Arc<Self::Membership>;
    /// The authorisation decision.
    fn authorisation(&self) -> &Arc<Self::Authorisation>;
    /// The directory changes reported.
    fn changes(&self) -> &Arc<Self::Changes>;
    /// The directory outbox, over the entries the repository directory writes.
    fn outbox(&self) -> &Arc<Self::Outbox>;
    /// The delivery of a repository's outbox entries to the directory changes.
    fn delivery(&self) -> &Arc<Self::Delivery>;
    /// The runner registry.
    fn registry(&self) -> &Arc<Self::Registry>;
    /// The job queue.
    fn queue(&self) -> &Arc<Self::Queue>;
    /// The check planning, over the job queue's jobs.
    fn planning(&self) -> &Arc<Self::Planning>;
    /// The cache refs.
    fn cache_refs(&self) -> &Arc<Self::CacheRefs>;
    /// The release refs.
    fn releases(&self) -> &Arc<Self::Releases>;
    /// The check definitions.
    fn definitions(&self) -> &Arc<Self::Definitions>;
    /// The principal directory.
    fn principals(&self) -> &Arc<Self::Principals>;
    /// The npm registries' rows.
    fn packages(&self) -> &Arc<Self::Packages>;
    /// The npm registries' tarballs, in memory in every deployment.
    fn tarballs(&self) -> &Arc<MemoryPackageTarballs>;

    /// The npm registries over this deployment's adapters, reached at [`NPM_URL`] and publishing
    /// at [`NPM_NOW`].
    fn npm(&self) -> PackagesService {
        PackagesService::new(
            PackagesAdapters {
                directory: self.directory().clone(),
                authorisation: self.authorisation().clone(),
                index: self.packages().clone(),
                tarballs: self.tarballs().clone(),
            },
            NPM_URL.parse().unwrap(),
            || NPM_NOW,
        )
    }
    /// The collection marks.
    fn marks(&self) -> &Arc<Self::Marks>;
    /// The grants and holds of uploads.
    fn holds(&self) -> &Arc<Self::Holds>;
    /// The job secrets.
    fn job_secrets(&self) -> &Arc<Self::Secrets>;

    /// Forgets the SHA-256 kept of every file of `repository`, as for files that were named
    /// before any was kept.
    fn forget_file_sha256(&self, repository: RepositoryId) -> impl Future<Output = ()> + Send;

    /// Where the job secrets are kept, sealed by the in-memory sealer.
    fn vault(&self) -> JobSecretVault {
        let store: Arc<dyn JobSecrets> = self.job_secrets().clone();
        JobSecretVault {
            store,
            sealer: Some(Arc::new(MemorySecretSealer)),
        }
    }

    /// Writes the entry of a further change to `repository`, apart from any deletion, and returns
    /// it.
    fn write_change(
        &self,
        repository: RepositoryId,
        kind: ChangeKind,
    ) -> impl Future<Output = RepositoryChange> + Send;

    /// Plans the checks of everything that has arrived on a `main`, as the check follower of a
    /// worker does (ADR 0118), with 0 as the time of any revert it leads to. A repository whose
    /// planning fails is left claimed, and its failure is in the test's output.
    fn follow(&self) -> impl Future<Output = ()> + Send
    where
        Self: Sync,
    {
        async move {
            let assembly = self.assembly();
            let follower = check_follower(
                assembly.post_land_checks_adapters(),
                assembly.marks.clone(),
                assembly.attempts,
                Arc::new(At(0)),
            );
            while matches!(follower.pass().await, Pass::Planned | Pass::Failed) {}
        }
    }

    /// The driving ports over this deployment's adapters, assembled as the application ships
    /// them, with members administered by codehub, uploads up to [`MAX_UPLOAD_SIZE`] bytes, the
    /// lease [`LEASE`] and the SPIFFE IDs [`SPIFFE_GRANTS`] grants.
    fn assembly(&self) -> Assembly {
        Assembly {
            objects: self.objects().clone(),
            incoming: self.objects().clone(),
            holds: self.holds().clone(),
            marks: self.marks().clone(),
            log: self.log().clone(),
            owed: self.owed().clone(),
            positions: self.positions().clone(),
            derived: self.derived().clone(),
            commits: self.commits().clone(),
            landings: self.landings(),
            drafts: self.drafts().clone(),
            directory: self.directory().clone(),
            authorisation: self.authorisation().clone(),
            membership: self.membership().clone(),
            queue: self.queue().clone(),
            planning: self.planning().clone(),
            cache_refs: self.cache_refs().clone(),
            releases: self.releases().clone(),
            registry: self.registry().clone(),
            definitions: self.definitions().clone(),
            changes: self.changes().clone(),
            delivery: self.delivery().clone(),
            identity: self.identity().clone(),
            principals: self.principals().clone(),
            administration: Administration::BuiltIn,
            retention: Retention::default(),
            max_upload_size: MAX_UPLOAD_SIZE,
            max_file_size: DEFAULT_MAX_FILE_SIZE,
            attempts: LandingAttempts::default(),
            outside_limit: OUTSIDE_LIMIT,
            pause: |time| Box::pin(tokio::time::sleep(time)),
            lease: LEASE,
            idle_expiry: None,
            spiffe: SPIFFE_GRANTS.parse().unwrap(),
        }
    }

    /// The repositories port over this deployment's adapters, administered by codehub.
    fn repositories(&self) -> RepositoriesService {
        self.assembly().repositories()
    }

    /// The repositories port over this deployment's adapters, with members administered as
    /// `administration` says.
    fn administered(&self, administration: Administration) -> RepositoriesService {
        let mut assembly = self.assembly();
        assembly.administration = administration;
        assembly.repositories()
    }

    /// The authentication port over this deployment's identity verification.
    fn authentication(&self) -> AuthenticationService {
        self.assembly().authentication()
    }

    /// Source control over this deployment's adapters, which queues no checks after a landing.
    fn source_control(&self) -> SourceControlService {
        let assembly = self.assembly();
        SourceControlService::new(
            SourceControlAdapters {
                objects: assembly.objects,
                incoming: assembly.incoming,
                holds: assembly.holds,
                log: assembly.log,
                derived: assembly.derived,
                commits: assembly.commits,
                landings: assembly.landings,
                drafts: assembly.drafts,
                cache_refs: assembly.cache_refs,
                queue: assembly.queue,
                releases: assembly.releases,
                directory: assembly.directory,
                authorisation: assembly.authorisation,
                definitions: assembly.definitions.clone(),
            },
            assembly.max_upload_size,
        )
        .with_proposers_drafting(assembly.administration == Administration::BuiltIn)
        .with_collection_marks(assembly.marks)
    }

    /// The identity `name` of the deployment's issuer.
    fn identity_of(name: &str) -> Identity {
        Identity::new("https://id.test", name).unwrap()
    }

    /// The id of the principal `name`, which authenticating as `name` gives it where it has none.
    fn principal_id(&self, name: &str) -> impl Future<Output = PrincipalId> + Send {
        async move { self.caller(name).await.principal().id() }
    }

    /// The credential the deployment registers for `name`.
    fn credential(name: &str) -> Credential {
        format!("token-{name}").parse().unwrap()
    }

    /// Registers a credential for the principal `name` and authenticates with it, through the
    /// authentication port.
    fn caller(&self, name: &str) -> impl Future<Output = Caller> + Send {
        async move {
            self.identity()
                .register(&Self::credential(name), Self::identity_of(name));
            self.authentication()
                .authenticate(&Presentation::bearer(Self::credential(name)))
                .await
                .unwrap()
        }
    }

    /// The bot `bot` acting for the principal `owner`: a token of the deployment's issuer with
    /// `owner` as its `sub` and `bot` as its `act`, issued for the device
    /// `grn:root/iam/device/d1` (ADR 0100), authenticated through the authentication port.
    fn bot(&self, owner: &str, bot: &str) -> impl Future<Output = Caller> + Send {
        async move {
            let credential: Credential = format!("token-{owner}-bot-{bot}").parse().unwrap();
            let identity = Self::identity_of(owner);
            let act = Act::from_entries(
                identity.issuer(),
                [ActEntry {
                    issuer: None,
                    subject: bot,
                }],
                Some("grn:root/iam/device/d1".to_owned()),
                None,
            )
            .unwrap()
            .unwrap();
            self.identity().register_acting(&credential, identity, act);
            self.authentication()
                .authenticate(&Presentation::bearer(credential))
                .await
                .unwrap()
        }
    }

    /// Creates the organisation `organisation`, which `owner` administers, holding the repository
    /// `app`, through the repositories port.
    fn repository(
        &self,
        owner: &Caller,
        organisation: &str,
    ) -> impl Future<Output = Repo<'_, Self>> + Send {
        async move {
            let organisation: OrganisationName = organisation.parse().unwrap();
            let name: RepositoryName = "app".parse().unwrap();
            self.repositories()
                .create_organisation(owner, &organisation)
                .await
                .unwrap();
            let id = self
                .repositories()
                .create_repository(owner, &organisation, &name)
                .await
                .unwrap();
            Repo { harness: self, id }
        }
    }
}

/// A party that is a member nowhere, for a change a test makes with no use case to allow it.
#[must_use]
pub fn someone() -> ChangedBy {
    ChangedBy {
        principal: PrincipalId::new_v7(1, [1; 10]),
        actor: None,
        as_administrator: false,
    }
}

/// One repository of a deployment.
pub struct Repo<'a, H> {
    /// The deployment holding the repository.
    pub harness: &'a H,
    /// The repository's identifier.
    pub id: RepositoryId,
}

/// The environment of a relay that runs in the real time of the test.
pub struct RealTime;

impl BackgroundEnvironment for RealTime {
    fn now(&self) -> i64 {
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        i64::try_from(since.as_secs()).unwrap()
    }

    fn monotonic(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }

    fn sleep(&self, duration: std::time::Duration) -> impl Future<Output = ()> + Send {
        tokio::time::sleep(duration)
    }

    fn log(&self, line: &str) {
        eprintln!("{line}");
    }
}

/// The environment of an expiry sweep in a test: a clock at the second given, and sleeps that
/// never end.
pub struct At(pub i64);

impl BackgroundEnvironment for At {
    fn now(&self) -> i64 {
        self.0
    }

    fn monotonic(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }

    fn sleep(&self, _duration: std::time::Duration) -> impl Future<Output = ()> + Send {
        std::future::pending()
    }

    fn log(&self, line: &str) {
        eprintln!("{line}");
    }
}

/// How long the workspaces of a test go idle before a sweep expires them.
pub const IDLE: std::time::Duration = std::time::Duration::from_secs(100);

/// Expiry over `drafts` and `deployment`'s other adapters, sweeping as of `now`.
pub async fn sweep<D: Deployment>(
    deployment: &D,
    drafts: std::sync::Arc<dyn DraftStore>,
    now: i64,
) {
    WorkspaceExpiry::new(
        ExpiryAdapters {
            drafts,
            queue: deployment.queue().clone(),
            cache_refs: deployment.cache_refs().clone(),
        },
        std::sync::Arc::new(At(now)),
        IDLE,
    )
    .sweep()
    .await;
}

/// A receiver that refuses every repository change, and counts the attempts.
#[derive(Default)]
pub struct Holding {
    attempts: std::sync::atomic::AtomicUsize,
}

impl Holding {
    /// How many repository changes were offered to it.
    pub fn attempts(&self) -> usize {
        self.attempts.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl DirectoryChanges for Holding {
    async fn repository_changed(&self, _change: &RepositoryChange) -> bool {
        self.attempts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        false
    }

    async fn organisation_changed(
        &self,
        _change: &app::port::driven::organisation::directory_changes::OrganisationChange,
    ) {
    }
}

/// The environment of a relay in a test that reads the outbox afterwards: a clock at the start of
/// time, so that what a failed delivery holds back is claimable at any time a test names, and
/// sleeps that never end.
pub struct Frozen;

impl BackgroundEnvironment for Frozen {
    fn now(&self) -> i64 {
        i64::MIN
    }

    fn monotonic(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }

    fn sleep(&self, _duration: std::time::Duration) -> impl Future<Output = ()> + Send {
        std::future::pending()
    }

    fn log(&self, _line: &str) {}
}

/// The relay of an in-memory deployment: it takes each creation's entry from the outbox and offers
/// it to a receiver that refuses it, so that the entry stays for the test to read.
pub struct HeldRelay {
    /// The receiver the relay delivers to.
    pub receiver: std::sync::Arc<Holding>,
    relay: DirectoryRelay<Frozen>,
}

impl HeldRelay {
    /// A relay over `outbox`.
    pub fn new(outbox: adapter_memory::MemoryDirectoryOutbox) -> Self {
        let receiver = std::sync::Arc::new(Holding::default());
        let relay = DirectoryRelay::new(
            std::sync::Arc::new(outbox),
            receiver.clone(),
            std::sync::Arc::new(Frozen),
            std::time::Duration::from_secs(2),
        );
        Self { receiver, relay }
    }
}

#[async_trait::async_trait]
impl Delivery for HeldRelay {
    async fn deliver(&self, repository: RepositoryId) {
        self.relay.deliver(repository).await;
    }
}

/// The draft name `name`.
pub fn draft(name: &str) -> DraftName {
    name.parse().unwrap()
}

/// The key of the cache ref of `cache` kept by the check `name` of the whole repository's folder,
/// whose scope is the whole repository.
pub fn root_cache_key(name: &str, cache: &str) -> CacheKey {
    CacheKey {
        check: CheckId {
            folder: Prefix::whole(),
            name: name.parse().unwrap(),
        },
        scope: CheckScope::new([Prefix::whole()]),
        path: cache.parse().unwrap(),
    }
}

/// The bot `grn:acme/iam/bot/b` acting for `owner`, its token delegating the actions `scope`
/// names, as authentication makes one once the token's checks pass (ADR 0102).
#[must_use]
pub fn scoped_bot(owner: &Caller, scope: &str) -> Caller {
    let act = Act::from_entries(
        owner.principal().identity().issuer(),
        [ActEntry {
            issuer: None,
            subject: "grn:acme/iam/bot/b",
        }],
        None,
        None,
    )
    .unwrap()
    .unwrap()
    .delegated(Delegation::new(Scope::parse(scope), u64::MAX));
    Caller::acting(owner.principal().clone(), act)
}

impl<H: Deployment> Repo<'_, H> {
    /// Stands in for the client uploading `content`: puts the bytes where an upload grant leads.
    pub async fn upload(&self, content: &str) -> Address {
        self.harness
            .objects()
            .put(self.id, content.as_bytes().to_vec())
            .await
            .unwrap()
    }

    /// Stands in for `caller` uploading `content` for its draft `draft` and the server accepting
    /// it: puts the bytes at their own key, and writes that the draft holds them (ADR 0113).
    pub async fn upload_for(&self, caller: &Caller, draft: &DraftName, content: &str) -> Address {
        let address = self.upload(content).await;
        self.hold_for(caller, draft, address).await;
        address
    }

    /// Writes that `caller`'s draft `draft` holds `address`, as an acceptance of its upload does.
    pub async fn hold_for(&self, caller: &Caller, draft: &DraftName, address: Address) {
        let held_by = HeldBy::Draft(DraftId {
            principal: caller.principal().id(),
            name: draft.clone(),
        });
        self.hold(&held_by, address).await;
    }

    /// Stands in for `held_by` uploading `content` and the server accepting it.
    pub async fn upload_by(&self, held_by: &HeldBy, content: &str) -> Address {
        let address = self.upload(content).await;
        self.hold(held_by, address).await;
        address
    }

    /// Stands in for the job or run `job` uploading `content` and the server accepting it.
    pub async fn upload_for_job(&self, job: u64, content: &str) -> Address {
        self.upload_by(&HeldBy::Job(JobId::new(job)), content).await
    }

    /// Registers for `held_by` the file of chunks `list`, which it holds, and has the `worker` name
    /// it and every other file pending (ADR 0126); answers where it stands then.
    pub async fn register(&self, held_by: &HeldBy, list: ChunkList) -> Registered {
        let ports = UploadPorts {
            incoming: self.harness.objects().clone(),
            objects: self.harness.objects().clone(),
            marks: self.harness.marks().clone(),
            holds: self.harness.holds().clone(),
        };
        let size = list.size();
        let (id, _) = register(
            &ports,
            self.id,
            held_by,
            &BTreeSet::new(),
            Registering { list, size },
            DEFAULT_MAX_FILE_SIZE,
            0,
        )
        .await
        .unwrap();
        let naming = LargeFileNaming {
            ports: ports.clone(),
            environment: Arc::new(At(0)),
        };
        while naming.step().await.unwrap() {}
        let holder = |registrant: &HeldBy| registrant == held_by;
        registered(&ports, self.id, holder, id)
            .await
            .unwrap()
            .unwrap()
    }

    /// Writes that `held_by` holds `address`, as an acceptance of its upload does.
    pub async fn hold(&self, held_by: &HeldBy, address: Address) {
        self.harness
            .holds()
            .hold(self.id, held_by, &[address], 0)
            .await
            .unwrap();
    }

    /// Uploads and stages each `(path, content)` as a regular file in `caller`'s draft `draft`.
    pub async fn stage(&self, caller: &Caller, draft: &DraftName, files: &[(&str, &str)]) {
        for (path, content) in files {
            let content = self.upload_for(caller, draft, content).await;
            let file = File {
                chunked: false,
                kind: FileKind::Regular,
                content,
            };
            self.harness
                .source_control()
                .stage(
                    caller,
                    self.id,
                    draft,
                    path.parse().unwrap(),
                    Change::File(file),
                    Vec::new(),
                )
                .await
                .unwrap();
        }
    }

    /// Lands `caller`'s `draft` through the source-control port.
    ///
    /// # Errors
    ///
    /// Returns the source-control error the landing fails with.
    pub async fn land(
        &self,
        caller: &Caller,
        draft: &DraftName,
        message: &str,
    ) -> Result<Address, SourceControlError> {
        let landing = Landing {
            message: message.to_owned(),
            timestamp: 0,
        };
        self.harness
            .source_control()
            .land(caller, self.id, draft, landing, None)
            .await
            .map(|landed| landed.changeset)
    }

    /// Where `main` points.
    pub async fn main(&self) -> Option<Address> {
        self.harness
            .log()
            .read_ref(self.id, Ref::Main)
            .await
            .unwrap()
    }

    /// The content of the file at `path` in `main`'s tree, if one is there.
    pub async fn read(&self, path: &str) -> Option<String> {
        let path: Path = path.parse().unwrap();
        let derived = self.harness.derived();
        let main = self.main().await?;
        let mut tree = derived.root(self.id, main).await.unwrap();
        let (name, directories) = path.components().split_last().unwrap();
        for directory in directories {
            match derived
                .tree(self.id, tree)
                .await
                .unwrap()
                .entries
                .get(directory)
            {
                Some(Entry::Directory(subtree)) => tree = *subtree,
                Some(Entry::File(_)) | None => return None,
            }
        }
        match derived.tree(self.id, tree).await.unwrap().entries.get(name) {
            Some(Entry::File(file)) => {
                let bytes = self
                    .harness
                    .objects()
                    .get(self.id, file.content)
                    .await
                    .unwrap();
                Some(String::from_utf8(bytes).unwrap())
            }
            Some(Entry::Directory(_)) | None => None,
        }
    }
}
