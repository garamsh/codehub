use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use app::domain::organisation::repository::RepositoryId;
use app::port::driven::organisation::backup_schedule::{
    BackupClaim, BackupSchedule, BackupScheduleError, Standing,
};
use app::port::driven::organisation::directory_purge::ClaimToken;

use crate::lock;
use crate::repository_directory::{BackupRow, Directory};

/// Which of a directory's two schedules a [`MemoryBackupSchedule`] keeps.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kept {
    /// The backups' (ADR 0071).
    Backups,
    /// The collections' (ADR 0083).
    Collections,
}

/// The backup schedule, or the collection schedule, of a
/// [`MemoryRepositoryDirectory`](crate::MemoryRepositoryDirectory)'s repositories.
pub struct MemoryBackupSchedule {
    directory: Arc<Mutex<Directory>>,
    kept: Kept,
}

impl MemoryBackupSchedule {
    pub(crate) fn new(directory: Arc<Mutex<Directory>>, kept: Kept) -> Self {
        Self { directory, kept }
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

    fn rows(&mut self, kept: Kept) -> &mut BTreeMap<RepositoryId, BackupRow> {
        match kept {
            Kept::Backups => &mut self.backups,
            Kept::Collections => &mut self.collections,
        }
    }

    fn rows_of(&self, kept: Kept) -> &BTreeMap<RepositoryId, BackupRow> {
        match kept {
            Kept::Backups => &self.backups,
            Kept::Collections => &self.collections,
        }
    }

    /// Gives every live repository without a row one, due at once.
    fn schedule_new(&mut self, kept: Kept) {
        let live: Vec<RepositoryId> = self
            .organisations
            .values()
            .flat_map(|repositories| repositories.values().copied())
            .filter(|id| self.standing(*id) == Some(Standing::Live))
            .collect();
        for id in live {
            self.rows(kept).entry(id).or_insert(BackupRow {
                due_at: i64::MIN,
                claim: None,
            });
        }
    }

    /// Claims the layout of `repository`, which no unlapsed claim holds.
    fn take(
        &mut self,
        kept: Kept,
        repository: RepositoryId,
        now: i64,
        lease: i64,
    ) -> Option<BackupClaim> {
        let standing = self.standing(repository)?;
        self.backup_claims = self.backup_claims.saturating_add(1);
        let token = ClaimToken::new(self.backup_claims);
        let row = self.rows(kept).get_mut(&repository)?;
        row.claim = Some((token, now.saturating_add(lease)));
        Some(BackupClaim {
            repository,
            token,
            standing,
        })
    }

    fn holds(&self, kept: Kept, claim: &BackupClaim, now: Option<i64>) -> bool {
        self.rows_of(kept)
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
        directory.schedule_new(self.kept);
        let due = directory
            .rows_of(self.kept)
            .iter()
            .filter(|(id, row)| {
                row.due_at <= now
                    && row.claim.is_none_or(|(_, until)| until <= now)
                    && directory.standing(**id).is_some()
            })
            .min_by_key(|(id, row)| (row.due_at, **id))
            .map(|(id, _)| *id);
        Ok(due.and_then(|repository| directory.take(self.kept, repository, now, lease)))
    }

    async fn claim_repository(
        &self,
        repository: RepositoryId,
        now: i64,
        lease: i64,
    ) -> Result<Option<BackupClaim>, BackupScheduleError> {
        let mut directory = lock(&self.directory);
        directory.schedule_new(self.kept);
        let free = directory
            .rows_of(self.kept)
            .get(&repository)
            .is_some_and(|row| row.claim.is_none_or(|(_, until)| until <= now));
        Ok(free
            .then(|| directory.take(self.kept, repository, now, lease))
            .flatten())
    }

    async fn renew(
        &self,
        claim: &BackupClaim,
        now: i64,
        lease: i64,
    ) -> Result<bool, BackupScheduleError> {
        let mut directory = lock(&self.directory);
        if !directory.holds(self.kept, claim, Some(now)) {
            return Ok(false);
        }
        if let Some(row) = directory.rows(self.kept).get_mut(&claim.repository) {
            row.claim = Some((claim.token, now.saturating_add(lease)));
        }
        Ok(true)
    }

    async fn finish(&self, claim: &BackupClaim, next: i64) -> Result<(), BackupScheduleError> {
        let mut directory = lock(&self.directory);
        if directory.holds(self.kept, claim, None)
            && let Some(row) = directory.rows(self.kept).get_mut(&claim.repository)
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
        if directory.holds(self.kept, claim, None) {
            directory.rows(self.kept).remove(&claim.repository);
        }
        Ok(())
    }

    async fn installation(&self) -> Result<String, BackupScheduleError> {
        Ok(lock(&self.directory).installation.id.clone())
    }
}
