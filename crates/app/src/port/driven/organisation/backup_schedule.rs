//! The backup schedule: which repository's layout is due for a backup or a prune, and the lease
//! that keeps two workers from backing up one repository at once (ADR 0071, point 10).

use std::fmt;

use crate::domain::organisation::repository::RepositoryId;
use crate::port::driven::organisation::directory_purge::ClaimToken;

/// Where the repository of a claimed layout stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Standing {
    /// Visible and not deleted: it is backed up, and its layout pruned keeping its newest bundle.
    Live,
    /// Deleted and not yet purged: its layout is pruned keeping its newest bundle.
    Deleted,
    /// Purged, so it has no row: its layout ages out whole.
    Gone,
}

/// A held claim on one repository's layout.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BackupClaim {
    /// The repository.
    pub repository: RepositoryId,
    /// Tells this claim from every other.
    pub token: ClaimToken,
    /// Where it stands.
    pub standing: Standing,
}

/// Keeps when each repository's layout is next due and who holds it.
#[async_trait::async_trait]
pub trait BackupSchedule: Send + Sync {
    /// Claims for `lease` seconds from `now` one layout whose turn is due by `now` and that no
    /// unlapsed claim holds, the longest due first. A visible repository never backed up is due
    /// at once. `None` where none is due.
    ///
    /// # Errors
    ///
    /// The schedule's [`BackupScheduleError`].
    async fn claim(&self, now: i64, lease: i64)
    -> Result<Option<BackupClaim>, BackupScheduleError>;

    /// Claims for `lease` seconds from `now` the layout of `repository`, due or not, as an
    /// operator's backup does. `None` where an unlapsed claim holds it, or where the repository is
    /// hidden or has no layout and is not visible.
    ///
    /// # Errors
    ///
    /// The schedule's [`BackupScheduleError`].
    async fn claim_repository(
        &self,
        repository: RepositoryId,
        now: i64,
        lease: i64,
    ) -> Result<Option<BackupClaim>, BackupScheduleError>;

    /// Extends `claim` to `lease` seconds from `now`; `false` where it is no longer held.
    ///
    /// # Errors
    ///
    /// The schedule's [`BackupScheduleError`].
    async fn renew(
        &self,
        claim: &BackupClaim,
        now: i64,
        lease: i64,
    ) -> Result<bool, BackupScheduleError>;

    /// Releases `claim`, the layout next due at `next`. Does nothing where it is no longer held.
    ///
    /// # Errors
    ///
    /// The schedule's [`BackupScheduleError`].
    async fn finish(&self, claim: &BackupClaim, next: i64) -> Result<(), BackupScheduleError>;

    /// Forgets the layout `claim` holds, once a purged repository's layout is gone. Does nothing
    /// where it is no longer held.
    ///
    /// # Errors
    ///
    /// The schedule's [`BackupScheduleError`].
    async fn forget(&self, claim: &BackupClaim) -> Result<(), BackupScheduleError>;

    /// The value this installation keeps for itself, unique to it: a backup records it, and
    /// neither a backup nor a prune touches a layout another installation's backups are in.
    ///
    /// # Errors
    ///
    /// The schedule's [`BackupScheduleError`].
    async fn installation(&self) -> Result<String, BackupScheduleError>;
}

/// Why the schedule did not answer; carries a description.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct BackupScheduleError(pub String);

impl fmt::Display for BackupScheduleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "backup schedule failed: {}", self.0)
    }
}

impl std::error::Error for BackupScheduleError {}
