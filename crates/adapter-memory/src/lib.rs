//! In-process implementations of the driven ports, holding their state in memory; tests
//! substitute them for the real technologies.

mod authorisation_decision;
mod backup_schedule;
mod bundle_store;
mod cache_refs;
mod changeset_log;
mod check_definitions;
mod check_planning;
mod check_positions;
mod collection_marks;
mod commits;
mod content_holds;
mod derived_data;
mod directory_changes;
mod directory_outbox;
mod directory_purge;
mod draft_store;
mod identity_token_issuance;
mod identity_verification;
mod job_queue;
mod job_secrets;
mod landings;
mod ledger;
mod membership;
mod object_store;
mod owed_checks;
mod package_index;
mod package_tarballs;
mod principal_directory;
mod rate_allowance;
mod registry_token_issuance;
mod release_refs;
mod repository_directory;
mod runner_registry;
mod secret_sealer;

use std::sync::{Mutex, MutexGuard, PoisonError};

pub use authorisation_decision::MemoryAuthorisationDecision;
pub use backup_schedule::MemoryBackupSchedule;
pub use bundle_store::{MemoryBundleDestination, MemoryBundleStore};
pub use cache_refs::MemoryCacheRefs;
pub use changeset_log::MemoryChangesetLog;
pub use check_definitions::MemoryCheckDefinitions;
pub use check_planning::MemoryCheckPlanning;
pub use check_positions::MemoryCheckPositions;
pub use collection_marks::MemoryCollectionMarks;
pub use commits::MemoryCommits;
pub use content_holds::MemoryContentHolds;
pub use derived_data::MemoryDerivedData;
pub use directory_changes::{MemoryDirectoryChanges, ReceivedChange};
pub use directory_outbox::MemoryDirectoryOutbox;
pub use directory_purge::{DirectoryClock, MemoryDirectoryPurge};
pub use draft_store::MemoryDraftStore;
pub use identity_token_issuance::MemoryIdentityTokenIssuance;
pub use identity_verification::MemoryIdentityVerification;
pub use job_queue::MemoryJobQueue;
pub use job_secrets::MemoryJobSecrets;
pub use landings::MemoryLandings;
pub use ledger::MemoryLedger;
pub use membership::MemoryMembership;
pub use object_store::{MemoryObjectStore, MemoryStoreMarker};
pub use owed_checks::MemoryOwedChecks;
pub use package_index::MemoryPackageIndex;
pub use package_tarballs::MemoryPackageTarballs;
pub use principal_directory::MemoryPrincipalDirectory;
pub use rate_allowance::MemoryRateAllowance;
pub use registry_token_issuance::{IssuedRecord, MemoryRegistryTokenIssuance};
pub use release_refs::MemoryReleaseRefs;
pub use repository_directory::{
    MemoryInstallation, MemoryInstallationRecord, MemoryRepositoryDirectory,
};
pub use runner_registry::MemoryRunnerRegistry;
pub use secret_sealer::MemorySecretSealer;

/// Locks `state`; a panic while it was held leaves no write half-applied, since every write is a
/// single map operation.
fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}
