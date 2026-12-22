use std::sync::{Arc, Mutex};

use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::tenancy::backup_schedule::{
    BackupClaim, BackupSchedule, BackupScheduleError, Standing,
};
use app::port::driven::tenancy::directory_purge::ClaimToken;

use crate::lock;
use crate::repository_directory::{BackupRow, Directory};

/// The backup schedule of a [`MemoryRepositoryDirectory`](crate::MemoryRepositoryDirectory)'s
/// repositories.
pub struct MemoryBackupSchedule {
    directory: Arc<Mutex<Directory>>,
}

impl MemoryBackupSchedule {
    pub(crate) fn new(directory: Arc<Mutex<Directory>>) -> Self {
        Self { directory }
    }
}

impl Directory {
    /// Where `repository` stands for its backups; `None` while it is hidden.
    fn standing(&self, repository: RepositoryId) -> Option<Standing> {
        if self.hidden.contains(&repository) {
            return None;
        }
        let Some((organisation, _)) = self.place_of(repository) else {
            return Some(Standing::Gone);
        };
        if self.deleted_repositories.contains_key(&repository)
            || self.deleted_organisations.contains_key(&organisation)
        {
            Some(Standing::Deleted)
        } else {
            Some(Standing::Live)
        }
    }

    /// Gives every live repository without a row one, due at once.
    fn schedule_new(&mut self) {
        let live: Vec<RepositoryId> = self
            .organisations
            .values()
            .flat_map(|repositories| repositories.values().copied())
            .filter(|id| self.standing(*id) == Some(Standing::Live))
            .collect();
        for id in live {
            self.backups.entry(id).or_insert(BackupRow {
                due_at: i64::MIN,
                claim: None,
            });
        }
    }

    /// Claims the layout of `repository`, which no unlapsed claim holds.
    fn take(&mut self, repository: RepositoryId, now: i64, lease: i64) -> Option<BackupClaim> {
        let standing = self.standing(repository)?;
        self.backup_claims = self.backup_claims.saturating_add(1);
        let token = ClaimToken::new(self.backup_claims);
        let row = self.backups.get_mut(&repository)?;
        row.claim = Some((token, now.saturating_add(lease)));
        Some(BackupClaim {
            repository,
            token,
            standing,
        })
    }

    fn holds(&self, claim: &BackupClaim, now: Option<i64>) -> bool {
        self.backups
            .get(&claim.repository)
            .and_then(|row| row.claim)
            .is_some_and(|(token, until)| token == claim.token && now.is_none_or(|now| until > now))
    }
}

#[async_trait::async_trait]
impl BackupSchedule for MemoryBackupSchedule {
    async fn claim(
        &self,
        now: i64,
        lease: i64,
    ) -> Result<Option<BackupClaim>, BackupScheduleError> {
        let mut directory = lock(&self.directory);
        directory.schedule_new();
        let due = directory
            .backups
            .iter()
            .filter(|(id, row)| {
                row.due_at <= now
                    && row.claim.is_none_or(|(_, until)| until <= now)
                    && directory.standing(**id).is_some()
            })
            .min_by_key(|(id, row)| (row.due_at, **id))
            .map(|(id, _)| *id);
        Ok(due.and_then(|repository| directory.take(repository, now, lease)))
    }

    async fn claim_repository(
        &self,
        repository: RepositoryId,
        now: i64,
        lease: i64,
    ) -> Result<Option<BackupClaim>, BackupScheduleError> {
        let mut directory = lock(&self.directory);
        directory.schedule_new();
        let free = directory
            .backups
            .get(&repository)
            .is_some_and(|row| row.claim.is_none_or(|(_, until)| until <= now));
        Ok(free
            .then(|| directory.take(repository, now, lease))
            .flatten())
    }

    async fn renew(
        &self,
        claim: &BackupClaim,
        now: i64,
        lease: i64,
    ) -> Result<bool, BackupScheduleError> {
        let mut directory = lock(&self.directory);
        if !directory.holds(claim, Some(now)) {
            return Ok(false);
        }
        if let Some(row) = directory.backups.get_mut(&claim.repository) {
            row.claim = Some((claim.token, now.saturating_add(lease)));
        }
        Ok(true)
    }

    async fn finish(&self, claim: &BackupClaim, next: i64) -> Result<(), BackupScheduleError> {
        let mut directory = lock(&self.directory);
        if directory.holds(claim, None)
            && let Some(row) = directory.backups.get_mut(&claim.repository)
        {
            *row = BackupRow {
                due_at: next,
                claim: None,
            };
        }
        Ok(())
    }

    async fn forget(&self, claim: &BackupClaim) -> Result<(), BackupScheduleError> {
        let mut directory = lock(&self.directory);
        if directory.holds(claim, None) {
            directory.backups.remove(&claim.repository);
        }
        Ok(())
    }

    async fn installation(&self) -> Result<String, BackupScheduleError> {
        Ok(lock(&self.directory).installation.0.clone())
    }
}
