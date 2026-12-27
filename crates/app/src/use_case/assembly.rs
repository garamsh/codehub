//! The one assembly of the driving ports from the driven ports, which the composition site and
//! every harness that serves the application build the shipped graph through.

use std::sync::Arc;
use std::time::Duration;

use ledger::port::driven::landings::Landings;

use crate::domain::organisation::deletion::Retention;
use crate::domain::organisation::spiffe::SpiffeGrants;
use crate::port::driven::checks::cache_refs::CacheRefs;
use crate::port::driven::checks::check_definitions::CheckDefinitions;
use crate::port::driven::checks::check_planning::CheckPlanning;
use crate::port::driven::checks::job_queue::JobQueue;
use crate::port::driven::checks::owed_checks::OwedChecks;
use crate::port::driven::checks::runner_registry::RunnerRegistry;
use crate::port::driven::index::derived_data::DerivedData;
use crate::port::driven::ledger::changeset_log::ChangesetLog;
use crate::port::driven::ledger::release_refs::ReleaseRefs;
use crate::port::driven::organisation::authorisation_decision::AuthorisationDecision;
use crate::port::driven::organisation::directory_changes::DirectoryChanges;
use crate::port::driven::organisation::identity_verification::IdentityVerification;
use crate::port::driven::organisation::membership::Membership;
use crate::port::driven::organisation::principal_directory::PrincipalDirectory;
use crate::port::driven::organisation::repository_directory::RepositoryDirectory;
use crate::port::driven::registry::registry_token_issuance::RegistryTokenIssuance;
use crate::port::driven::store::collection_marks::CollectionMarks;
use crate::port::driven::store::commits::Commits;
use crate::port::driven::store::content_holds::ContentHolds;
use crate::port::driven::store::incoming_uploads::IncomingUploads;
use crate::port::driven::store::object_store::ObjectStore;
use crate::port::driven::workspaces::draft_store::DraftStore;
use crate::use_case::checks::jobs::{JobsAdapters, JobsService};
use crate::use_case::checks::owed_checks_relay::OwedChecksRelay;
use crate::use_case::checks::post_land_checks::{PostLandChecks, PostLandChecksAdapters};
use crate::use_case::checks::runners::{RunnersAdapters, RunnersService};
use crate::use_case::checks::runs::{RunsAdapters, RunsService};
use crate::use_case::checks::secrets::{JobSecretVault, SecretsAdapters, SecretsService};
use crate::use_case::checks::{ChecksAdapters, ChecksService};
use crate::use_case::environment::{BackgroundEnvironment, Pause};
use crate::use_case::ledger::landing_attempts::LandingAttempts;
use crate::use_case::organisation::administration::Administration;
use crate::use_case::organisation::authentication::AuthenticationService;
use crate::use_case::organisation::members::{MembersAdapters, MembersService};
use crate::use_case::organisation::relay::Delivery;
use crate::use_case::organisation::repositories::{RepositoriesAdapters, RepositoriesService};
use crate::use_case::registry::registry_token::{RegistryTokenAdapters, RegistryTokenService};
use crate::use_case::store::kept_objects::KeptObjects;
use crate::use_case::workspaces::repository_list::RepositoryListService;
use crate::use_case::workspaces::source_control::{SourceControlAdapters, SourceControlService};

/// The driving ports as the application ships them, over the driven ports it is given: source
/// control queues the checks of each landing, and the jobs and the checks revert a changeset
/// whose blocking check failed. Its fields are what the driving ports are built over.
pub struct Assembly {
    /// Stores blobs.
    pub objects: Arc<dyn ObjectStore>,
    /// The store's `incoming/`, where uploads go until they are accepted (ADR 0113).
    pub incoming: Arc<dyn IncomingUploads>,
    /// Who holds what each accepted upload brought.
    pub holds: Arc<dyn ContentHolds>,
    /// Holds the collection marks, which every reference to an object and every object the
    /// services write is kept from collection by (ADR 0083).
    pub marks: Arc<dyn CollectionMarks>,
    /// Stores changesets and the refs.
    pub log: Arc<dyn ChangesetLog>,
    /// Holds the entries of the checks landings owe, which `log`'s swaps of `main` write.
    pub owed: Arc<dyn OwedChecks>,
    /// Stores derived data.
    pub derived: Arc<dyn DerivedData>,
    /// Stores each commit with its folders, for `log` and `derived` to read.
    pub commits: Arc<dyn Commits>,
    /// Records each landing and moves `main` with it.
    pub landings: Arc<dyn Landings>,
    /// Stores drafts.
    pub drafts: Arc<dyn DraftStore>,
    /// Keeps organisations and repositories.
    pub directory: Arc<dyn RepositoryDirectory>,
    /// Says what callers may do.
    pub authorisation: Arc<dyn AuthorisationDecision>,
    /// Keeps members and their grants.
    pub membership: Arc<dyn Membership>,
    /// Holds the release refs.
    pub releases: Arc<dyn ReleaseRefs>,
    /// Holds the jobs.
    pub queue: Arc<dyn JobQueue>,
    /// Plans the checks of each landing, over the same jobs.
    pub planning: Arc<dyn CheckPlanning>,
    /// Holds the cache refs.
    pub cache_refs: Arc<dyn CacheRefs>,
    /// Finds the callers' registrations.
    pub registry: Arc<dyn RunnerRegistry>,
    /// Reads the check definitions.
    pub definitions: Arc<dyn CheckDefinitions>,
    /// Receives each organisation creation.
    pub changes: Arc<dyn DirectoryChanges>,
    /// Delivers the entries of a repository's creation once it has committed.
    pub delivery: Arc<dyn Delivery>,
    /// Verifies credentials.
    pub identity: Arc<dyn IdentityVerification>,
    /// Keeps the principals and the identities linked to each.
    pub principals: Arc<dyn PrincipalDirectory>,
    /// Whether members are kept here or in an external directory.
    pub administration: Administration,
    /// How long what is deleted is kept before its purge is due.
    pub retention: Retention,
    /// The largest upload source control grants, in bytes.
    pub max_upload_size: u64,
    /// The largest file source control and jobs record, chunked or not, in bytes.
    pub max_file_size: u64,
    /// How many times a landing or a revert that lost the compare-and-swap on `main` is tried.
    pub attempts: LandingAttempts,
    /// How long an outside's answer is used for a landing, from when it was asked (ADR 0117).
    pub outside_limit: Duration,
    /// How the wait for an outside's answers is ended at that limit.
    pub pause: Pause,
    /// How long a claim or a heartbeat holds a job, in seconds.
    pub lease: i64,
    /// How long a workspace is held without a record before it expires; `None` where expiry is
    /// off. Source control tells it; [`crate::use_case::workspaces::expiry`] does the closing.
    pub idle_expiry: Option<Duration>,
    /// Which SPIFFE IDs each organisation may register a runner by.
    pub spiffe: SpiffeGrants,
}

/// The source control the application ships: the landing of checks queued after each landing.
pub type ShippedSourceControl = SourceControlService<Arc<PostLandChecks>>;

/// A relay that queues, through post-land checks over `adapters` and `attempts`, the checks of the
/// landings `grace` ago or earlier that left theirs unqueued. The files its reverts merge are kept
/// from collection by `marks` (ADR 0083).
pub fn owed_checks_relay<E>(
    adapters: PostLandChecksAdapters,
    marks: Arc<dyn CollectionMarks>,
    attempts: LandingAttempts,
    environment: Arc<E>,
    grace: Duration,
) -> OwedChecksRelay<E>
where
    E: BackgroundEnvironment + Send + Sync,
{
    let adapters = PostLandChecksAdapters {
        objects: Arc::new(KeptObjects {
            objects: adapters.objects,
            marks,
        }),
        ..adapters
    };
    OwedChecksRelay::new(adapters, attempts, environment, grace)
}

impl Assembly {
    /// The object store, whose writes keep what they write from collection (ADR 0083).
    fn kept_objects(&self) -> Arc<dyn ObjectStore> {
        Arc::new(KeptObjects {
            objects: Arc::clone(&self.objects),
            marks: Arc::clone(&self.marks),
        })
    }

    /// The authentication port.
    pub fn authentication(&self) -> AuthenticationService {
        AuthenticationService::new(Arc::clone(&self.identity), Arc::clone(&self.principals))
    }

    /// The repositories port.
    pub fn repositories(&self) -> RepositoriesService {
        RepositoriesService::new(
            RepositoriesAdapters {
                directory: Arc::clone(&self.directory),
                authorisation: Arc::clone(&self.authorisation),
                membership: Arc::clone(&self.membership),
                changes: Arc::clone(&self.changes),
                delivery: Arc::clone(&self.delivery),
            },
            self.administration,
            self.retention,
        )
    }

    /// The repository list port.
    pub fn repository_list(&self) -> RepositoryListService {
        RepositoryListService::new(self.repositories(), Arc::clone(&self.log))
    }

    /// The members port.
    pub fn members(&self) -> MembersService {
        MembersService::new(
            MembersAdapters {
                directory: Arc::clone(&self.directory),
                authorisation: Arc::clone(&self.authorisation),
                membership: Arc::clone(&self.membership),
                principals: Arc::clone(&self.principals),
            },
            self.administration,
        )
    }

    /// The registry token port of the registry `service`, signing through `issuance` and reading
    /// the time in seconds since 1970-01-01T00:00:00Z from `now`.
    pub fn registry_token(
        &self,
        issuance: Arc<dyn RegistryTokenIssuance>,
        service: String,
        now: fn() -> i64,
    ) -> RegistryTokenService {
        RegistryTokenService::new(
            RegistryTokenAdapters {
                directory: Arc::clone(&self.directory),
                authorisation: Arc::clone(&self.authorisation),
                issuance,
            },
            service,
            now,
        )
    }

    /// The source-control port, which queues the checks of each landing.
    pub fn source_control(&self) -> ShippedSourceControl {
        SourceControlService::new(
            SourceControlAdapters {
                objects: Arc::clone(&self.objects),
                incoming: Arc::clone(&self.incoming),
                holds: Arc::clone(&self.holds),
                log: Arc::clone(&self.log),
                derived: Arc::clone(&self.derived),
                commits: Arc::clone(&self.commits),
                landings: Arc::clone(&self.landings),
                drafts: Arc::clone(&self.drafts),
                cache_refs: Arc::clone(&self.cache_refs),
                queue: Arc::clone(&self.queue),
                releases: Arc::clone(&self.releases),
                directory: Arc::clone(&self.directory),
                authorisation: Arc::clone(&self.authorisation),
                definitions: Arc::clone(&self.definitions),
            },
            self.max_upload_size,
        )
        .with_collection_marks(Arc::clone(&self.marks))
        .with_landing_attempts(self.attempts)
        .with_outside_limit(self.outside_limit, self.pause)
        .with_max_file_size(self.max_file_size)
        .with_idle_expiry(self.idle_expiry)
        .with_proposers_drafting(self.administration == Administration::BuiltIn)
        .with_after_landing(self.post_land_checks())
    }

    /// The post-land checks, which source control, the jobs and the checks are each handed.
    fn post_land_checks(&self) -> Arc<PostLandChecks> {
        Arc::new(PostLandChecks::new(
            self.post_land_checks_adapters(),
            self.attempts,
        ))
    }

    /// The driven ports of the post-land checks, which the owed-checks relay is built over too.
    pub fn post_land_checks_adapters(&self) -> PostLandChecksAdapters {
        PostLandChecksAdapters {
            objects: self.kept_objects(),
            holds: Arc::clone(&self.holds),
            derived: Arc::clone(&self.derived),
            commits: Arc::clone(&self.commits),
            landings: Arc::clone(&self.landings),
            log: Arc::clone(&self.log),
            directory: Arc::clone(&self.directory),
            queue: Arc::clone(&self.queue),
            planning: Arc::clone(&self.planning),
            definitions: Arc::clone(&self.definitions),
            owed: Arc::clone(&self.owed),
        }
    }

    /// The runners port.
    pub fn runners(&self) -> RunnersService {
        RunnersService::new(RunnersAdapters {
            registry: Arc::clone(&self.registry),
            queue: Arc::clone(&self.queue),
            directory: Arc::clone(&self.directory),
            authorisation: Arc::clone(&self.authorisation),
            principals: Arc::clone(&self.principals),
            spiffe: self.spiffe.clone(),
        })
    }

    /// The jobs port.
    pub fn jobs(&self) -> JobsService {
        JobsService::new(
            JobsAdapters {
                registry: Arc::clone(&self.registry),
                queue: Arc::clone(&self.queue),
                planning: Arc::clone(&self.planning),
                cache_refs: Arc::clone(&self.cache_refs),
                objects: Arc::clone(&self.objects),
                incoming: Arc::clone(&self.incoming),
                holds: Arc::clone(&self.holds),
                derived: Arc::clone(&self.derived),
                log: Arc::clone(&self.log),
                drafts: Arc::clone(&self.drafts),
                authorisation: Arc::clone(&self.authorisation),
                directory: Arc::clone(&self.directory),
                principals: Arc::clone(&self.principals),
            },
            self.post_land_checks(),
            self.lease,
        )
        .with_collection_marks(Arc::clone(&self.marks))
        .with_max_file_size(self.max_file_size)
    }

    /// The secrets port over `vault`, where the job secrets are kept and sealed (ADR 0111); the
    /// jobs port hands the same vault's secrets to trusted jobs through
    /// [`JobsService::with_secrets`].
    pub fn secrets(&self, vault: JobSecretVault) -> SecretsService {
        SecretsService::new(SecretsAdapters {
            directory: Arc::clone(&self.directory),
            authorisation: Arc::clone(&self.authorisation),
            vault,
        })
    }

    /// The checks port.
    pub fn checks(&self) -> ChecksService {
        ChecksService::new(
            ChecksAdapters {
                queue: Arc::clone(&self.queue),
                planning: Arc::clone(&self.planning),
                log: Arc::clone(&self.log),
                directory: Arc::clone(&self.directory),
                authorisation: Arc::clone(&self.authorisation),
                objects: self.kept_objects(),
                derived: Arc::clone(&self.derived),
                definitions: Arc::clone(&self.definitions),
                drafts: Arc::clone(&self.drafts),
            },
            self.post_land_checks(),
        )
    }

    /// The runs port.
    pub fn runs(&self) -> RunsService {
        RunsService::new(RunsAdapters {
            queue: Arc::clone(&self.queue),
            directory: Arc::clone(&self.directory),
            authorisation: Arc::clone(&self.authorisation),
            drafts: Arc::clone(&self.drafts),
            derived: Arc::clone(&self.derived),
            objects: self.kept_objects(),
            log: Arc::clone(&self.log),
            cache_refs: Arc::clone(&self.cache_refs),
            definitions: Arc::clone(&self.definitions),
        })
    }
}
