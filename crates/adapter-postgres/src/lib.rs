//! PostgreSQL implementations of the driven ports (ADR 0013, ADR 0021, ADR 0022).
//!
//! A server opens one [`Database`], applies its migrations with [`Database::migrate`], and builds
//! each adapter over it.

mod authorisation_decision;
mod backlog;
mod backup_schedule;
mod cache_refs;
mod changeset_log;
mod check_planning;
mod collection_marks;
mod content_holds;
mod conversion;
mod database;
mod derived_data;
mod directory_outbox;
mod directory_purge;
mod draft_store;
mod installation;
mod job_queue;
mod job_rows;
mod job_secrets;
mod ledger;
mod membership;
mod owed_checks;
mod package_index;
mod primary;
mod principal_directory;
mod rate_allowance;
mod release_refs;
mod repository_directory;
mod retry;
mod runner_registry;
mod runs;
mod statements;

pub use authorisation_decision::PostgresAuthorisationDecision;
pub use backlog::PostgresBacklog;
pub use backup_schedule::PostgresBackupSchedule;
pub use cache_refs::PostgresCacheRefs;
pub use changeset_log::PostgresChangesetLog;
pub use check_planning::PostgresCheckPlanning;
pub use collection_marks::PostgresCollectionMarks;
pub use content_holds::PostgresContentHolds;
pub use database::{Database, DatabaseError, PoolState, PostgresOptions};
pub use derived_data::PostgresDerivedData;
pub use directory_outbox::PostgresDirectoryOutbox;
pub use directory_purge::PostgresDirectoryPurge;
pub use draft_store::PostgresDraftStore;
pub use installation::PostgresInstallation;
pub use job_queue::PostgresJobQueue;
pub use job_secrets::PostgresJobSecrets;
pub use ledger::PostgresLedger;
pub use membership::PostgresMembership;
pub use owed_checks::PostgresOwedChecks;
pub use package_index::PostgresPackageIndex;
pub use principal_directory::PostgresPrincipalDirectory;
pub use rate_allowance::PostgresRateAllowance;
pub use release_refs::PostgresReleaseRefs;
pub use repository_directory::PostgresRepositoryDirectory;
pub use runner_registry::PostgresRunnerRegistry;
