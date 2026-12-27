//! PostgreSQL implementations of the driven ports (ADR 0013, ADR 0021, ADR 0022).
//!
//! A server opens one [`Database`], applies its migrations with [`Database::migrate`], and builds
//! each adapter over it.

mod checks;
mod conversion;
mod database;
mod index;
mod ledger;
mod organisation;
mod primary;
mod registry;
mod retry;
mod statements;
mod store;
mod workspaces;

pub use checks::backlog::PostgresBacklog;
pub use checks::cache_refs::PostgresCacheRefs;
pub use checks::check_planning::PostgresCheckPlanning;
pub use checks::check_positions::PostgresCheckPositions;
pub use checks::job_queue::PostgresJobQueue;
pub use checks::job_secrets::PostgresJobSecrets;
pub use checks::owed_checks::PostgresOwedChecks;
pub use checks::runner_registry::PostgresRunnerRegistry;
pub use database::{Database, DatabaseError, PoolState, PostgresOptions};
pub use index::derived_data::PostgresDerivedData;
pub use ledger::PostgresLedger;
pub use ledger::changeset_log::PostgresChangesetLog;
pub use ledger::release_refs::PostgresReleaseRefs;
pub use organisation::authorisation_decision::PostgresAuthorisationDecision;
pub use organisation::backup_schedule::PostgresBackupSchedule;
pub use organisation::directory_outbox::PostgresDirectoryOutbox;
pub use organisation::directory_purge::PostgresDirectoryPurge;
pub use organisation::installation::PostgresInstallation;
pub use organisation::membership::PostgresMembership;
pub use organisation::principal_directory::PostgresPrincipalDirectory;
pub use organisation::rate_allowance::PostgresRateAllowance;
pub use organisation::repository_directory::PostgresRepositoryDirectory;
pub use registry::package_index::PostgresPackageIndex;
pub use store::collection_marks::PostgresCollectionMarks;
pub use store::commits::PostgresCommits;
pub use store::content_holds::PostgresContentHolds;
pub use workspaces::draft_store::PostgresDraftStore;
