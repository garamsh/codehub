use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use app::domain::organisation::deletion::Deletion;
use app::domain::organisation::description::Description;
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::organisation::principal::ChangedBy;
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::organisation::directory_changes::{ChangeKind, RepositoryChange};
use app::port::driven::organisation::directory_purge::ClaimToken;
use app::port::driven::organisation::ownership::{
    InstallationCheck, OwnershipError, Recorded, Stamp,
};
use app::port::driven::organisation::repository_directory::{
    DirectoryError, RepositoryDirectory, RepositoryEntry,
};

use crate::backup_schedule::{Kept, MemoryBackupSchedule};
use crate::directory_outbox::MemoryDirectoryOutbox;
use crate::directory_purge::MemoryDirectoryPurge;
use crate::job_queue::{Cancellation, MemoryJobQueue};
use crate::lock;

/// An outbox entry and the time its lease lapses; an entry never claimed has lapsed already.
pub(crate) struct Entry {
    pub(crate) change: RepositoryChange,
    pub(crate) lease_expires_at: i64,
}

#[derive(Default)]
pub(crate) struct Directory {
    pub(crate) organisations: BTreeMap<OrganisationName, BTreeMap<RepositoryName, RepositoryId>>,
    repositories: u64,
    /// The description of each repository given one other than the empty description.
    descriptions: BTreeMap<RepositoryId, Description>,
    /// The repositories created hidden and not yet revealed.
    pub(crate) hidden: BTreeSet<RepositoryId>,
    /// When the import of each hidden repository last made progress.
    pub(crate) import_progress: BTreeMap<RepositoryId, i64>,
    /// The entries not yet deleted, in the order written.
    pub(crate) outbox: Vec<Entry>,
    /// The sequence of the last change written for each repository.
    sequences: BTreeMap<RepositoryId, u64>,
    /// When each deleted organisation was deleted.
    pub(crate) deleted_organisations: BTreeMap<OrganisationName, i64>,
    pub(crate) deleted_repositories: BTreeMap<RepositoryId, Tombstone>,
    /// When each purge claim lapses, and its token. An entry says the purge has started, and none is cleared
    /// while what it covers is left.
    pub(crate) repository_leases: BTreeMap<RepositoryId, PurgeLease>,
    pub(crate) organisation_leases: BTreeMap<OrganisationName, PurgeLease>,
    /// The token of the latest purge claim.
    pub(crate) purge_claims: u64,
    /// When each layout backed up so far is next due, and its claim; kept past a purge.
    pub(crate) backups: BTreeMap<RepositoryId, BackupRow>,
    /// When each repository is next collected, and its claim (ADR 0083).
    pub(crate) collections: BTreeMap<RepositoryId, BackupRow>,
    /// The token of the latest backup claim.
    pub(crate) backup_claims: u64,
    /// This directory's installation, unlike every other directory's in the process.
    pub(crate) installation: Installation,
}

/// What an installation keeps for itself: its value, which each directory made gets its own,
/// and the stamps of its store's mark.
pub(crate) struct Installation {
    pub(crate) id: String,
    stamp: Option<Stamp>,
    next: Option<Stamp>,
    /// Holds off a check of the installation while another runs.
    checks: Arc<tokio::sync::Mutex<()>>,
}

impl Default for Installation {
    fn default() -> Self {
        static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self {
            id: format!("memory-{made}"),
            stamp: None,
            next: None,
            checks: Arc::default(),
        }
    }
}

/// When a repository's layout is next due, and the claim on it.
#[derive(Clone, Copy)]
pub(crate) struct BackupRow {
    pub(crate) due_at: i64,
    /// Its token and when it lapses.
    pub(crate) claim: Option<(ClaimToken, i64)>,
}

#[derive(Clone, Copy)]
pub(crate) struct PurgeLease {
    pub(crate) until: i64,
    /// None where only the claim of one of the organisation's repositories ended its undeletion.
    pub(crate) token: Option<ClaimToken>,
    /// When a repository's first look ended, once it has.
    pub(crate) looked: Option<i64>,
}

#[derive(Clone, Copy)]
pub(crate) struct Tombstone {
    pub(crate) deleted_at: i64,
    pub(crate) with_organisation: bool,
}

impl Directory {
    /// The identifier of `organisation`/`repository`, deleted or not.
    fn holder(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Option<RepositoryId> {
        self.organisations
            .get(organisation)?
            .get(repository)
            .copied()
    }

    /// The organisation and name of `repository`, deleted or not.
    pub(crate) fn place_of(
        &self,
        repository: RepositoryId,
    ) -> Option<(OrganisationName, RepositoryName)> {
        self.organisations
            .iter()
            .find_map(|(organisation, repositories)| {
                repositories
                    .iter()
                    .find(|(_, id)| **id == repository)
                    .map(|(name, _)| (organisation.clone(), name.clone()))
            })
    }

    /// Writes the entry of a further change to `repository`, with a sequence one above its last.
    fn record(&mut self, repository: RepositoryId, kind: ChangeKind) -> Option<RepositoryChange> {
        let (organisation, name) = self.place_of(repository)?;
        let sequence = self
            .sequences
            .get(&repository)
            .copied()
            .unwrap_or(0)
            .saturating_add(1);
        self.sequences.insert(repository, sequence);
        let change = RepositoryChange {
            organisation,
            name,
            repository,
            kind,
            sequence,
        };
        self.outbox.push(Entry {
            change: change.clone(),
            lease_expires_at: i64::MIN,
        });
        Some(change)
    }

    /// The identifier of `organisation`/`repository` where it is neither deleted nor hidden.
    fn visible(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError> {
        self.holder(organisation, repository)
            .filter(|id| self.is_visible(*id))
            .ok_or_else(|| {
                DirectoryError::RepositoryNotFound(organisation.clone(), repository.clone())
            })
    }

    fn is_visible(&self, repository: RepositoryId) -> bool {
        !self.deleted_repositories.contains_key(&repository) && !self.hidden.contains(&repository)
    }

    fn entry(&self, name: &RepositoryName, id: RepositoryId) -> RepositoryEntry {
        RepositoryEntry {
            name: name.clone(),
            id,
            description: self.descriptions.get(&id).cloned().unwrap_or_default(),
        }
    }

    fn deleted(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError> {
        self.holder(organisation, repository)
            .filter(|id| {
                self.deleted_repositories.contains_key(id)
                    && !self.repository_leases.contains_key(id)
                    && !self.deleted_organisations.contains_key(organisation)
            })
            .ok_or_else(|| {
                DirectoryError::RepositoryNotFound(organisation.clone(), repository.clone())
            })
    }
}

/// Seconds since 1970-01-01T00:00:00Z.
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// A repository directory in memory; it numbers repositories from 1 in creation order, and writes
/// each change as an outbox entry under the lock the change is made in. A deletion cancels work
/// only in the queue it is [`MemoryRepositoryDirectory::cancelling`].
#[derive(Default)]
pub struct MemoryRepositoryDirectory {
    pub(crate) directory: Arc<Mutex<Directory>>,
    cancellation: Option<Cancellation>,
}

impl MemoryRepositoryDirectory {
    /// An empty directory whose deletions cancel the unfinished jobs and runs of `queue`.
    #[must_use]
    pub fn cancelling(queue: &MemoryJobQueue) -> Self {
        Self {
            directory: Arc::default(),
            cancellation: Some(queue.cancellation()),
        }
    }

    /// The outbox over the entries this directory writes.
    #[must_use]
    pub fn outbox(&self) -> MemoryDirectoryOutbox {
        MemoryDirectoryOutbox::new(Arc::clone(&self.directory))
    }

    /// The purge over this directory's deletions.
    #[must_use]
    pub fn purge(&self) -> MemoryDirectoryPurge {
        MemoryDirectoryPurge::new(Arc::clone(&self.directory))
    }

    /// The backup schedule of this directory's repositories.
    #[must_use]
    pub fn backups(&self) -> MemoryBackupSchedule {
        MemoryBackupSchedule::new(Arc::clone(&self.directory), Kept::Backups)
    }

    /// The installation this directory records (issue #468).
    #[must_use]
    pub fn installation(&self) -> MemoryInstallation {
        MemoryInstallation {
            directory: Arc::clone(&self.directory),
        }
    }

    /// The collection schedule of this directory's repositories (ADR 0083).
    #[must_use]
    pub fn collections(&self) -> MemoryBackupSchedule {
        MemoryBackupSchedule::new(Arc::clone(&self.directory), Kept::Collections)
    }

    /// Writes the entry of a further change to `repository`, with a sequence one above its last,
    /// without changing the repository. `None` where there is no such repository.
    #[must_use]
    pub fn record_change(
        &self,
        repository: RepositoryId,
        kind: ChangeKind,
    ) -> Option<RepositoryChange> {
        lock(&self.directory).record(repository, kind)
    }

    fn cancel(&self, repositories: &[RepositoryId]) {
        if let Some(cancellation) = &self.cancellation {
            cancellation.cancel(repositories);
        }
    }
}

impl Directory {
    /// Refuses a deleted organisation.
    fn require_live(&self, organisation: &OrganisationName) -> Result<(), DirectoryError> {
        match self.deleted_organisations.get(organisation) {
            Some(&deleted_at) => Err(DirectoryError::OrganisationDeleted {
                organisation: organisation.clone(),
                deleted_at,
            }),
            None => Ok(()),
        }
    }

    /// Adds `repository` to `organisation` under the next identifier, writing no outbox entry.
    fn add(
        &mut self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError> {
        self.require_live(organisation)?;
        if let Some(tombstone) = self
            .holder(organisation, repository)
            .and_then(|held| self.deleted_repositories.get(&held))
        {
            return Err(DirectoryError::RepositoryDeleted {
                organisation: organisation.clone(),
                repository: repository.clone(),
                deleted_at: tombstone.deleted_at,
            });
        }
        let id = RepositoryId::new(self.repositories.saturating_add(1));
        let repositories = self
            .organisations
            .get_mut(organisation)
            .ok_or_else(|| DirectoryError::OrganisationNotFound(organisation.clone()))?;
        if repositories.contains_key(repository) {
            return Err(DirectoryError::RepositoryExists(
                organisation.clone(),
                repository.clone(),
            ));
        }
        repositories.insert(repository.clone(), id);
        self.repositories = self.repositories.saturating_add(1);
        self.sequences.insert(id, 1);
        Ok(id)
    }

    /// Writes the outbox entry of the creation of `repository`.
    fn announce(
        &mut self,
        organisation: OrganisationName,
        name: RepositoryName,
        repository: RepositoryId,
    ) {
        self.outbox.push(Entry {
            change: RepositoryChange {
                organisation,
                name,
                repository,
                kind: ChangeKind::Created,
                sequence: 1,
            },
            lease_expires_at: i64::MIN,
        });
    }
}

#[async_trait::async_trait]
impl RepositoryDirectory for MemoryRepositoryDirectory {
    async fn create_organisation(
        &self,
        name: &OrganisationName,
        _: &ChangedBy,
    ) -> Result<(), DirectoryError> {
        let mut directory = lock(&self.directory);
        if let Some(&deleted_at) = directory.deleted_organisations.get(name) {
            return Err(DirectoryError::OrganisationDeleted {
                organisation: name.clone(),
                deleted_at,
            });
        }
        if directory.organisations.contains_key(name) {
            return Err(DirectoryError::OrganisationExists(name.clone()));
        }
        directory
            .organisations
            .insert(name.clone(), BTreeMap::new());
        Ok(())
    }

    async fn create_described_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        description: &Description,
    ) -> Result<RepositoryId, DirectoryError> {
        let mut directory = lock(&self.directory);
        let id = directory.add(organisation, repository)?;
        directory.descriptions.insert(id, description.clone());
        directory.announce(organisation.clone(), repository.clone(), id);
        Ok(id)
    }

    async fn describe_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        description: &Description,
    ) -> Result<RepositoryId, DirectoryError> {
        let mut directory = lock(&self.directory);
        let id = directory.visible(organisation, repository)?;
        directory.descriptions.insert(id, description.clone());
        Ok(id)
    }

    async fn create_hidden_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError> {
        let mut directory = lock(&self.directory);
        let id = directory.add(organisation, repository)?;
        directory.hidden.insert(id);
        directory.import_progress.insert(id, now());
        Ok(id)
    }

    async fn record_import_progress(&self, repository: RepositoryId) -> Result<(), DirectoryError> {
        let mut directory = lock(&self.directory);
        if !directory.hidden.contains(&repository)
            || directory.repository_leases.contains_key(&repository)
        {
            return Err(DirectoryError::Backend(format!(
                "repository {repository} takes no import"
            )));
        }
        directory.import_progress.insert(repository, now());
        Ok(())
    }

    async fn reveal_repository(&self, repository: RepositoryId) -> Result<(), DirectoryError> {
        let mut directory = lock(&self.directory);
        let (organisation, name) = directory.place_of(repository).ok_or_else(|| {
            DirectoryError::Backend(format!("no repository has the identifier {repository}"))
        })?;
        if directory.hidden.contains(&repository) {
            if directory.repository_leases.contains_key(&repository) {
                return Err(DirectoryError::Backend(format!(
                    "repository {repository} is being purged"
                )));
            }
            directory.require_live(&organisation)?;
            directory.hidden.remove(&repository);
            directory.announce(organisation, name, repository);
        }
        Ok(())
    }

    async fn find_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError> {
        lock(&self.directory).visible(organisation, repository)
    }

    async fn repositories_of(
        &self,
        organisation: &OrganisationName,
    ) -> Result<Vec<(RepositoryName, RepositoryId)>, DirectoryError> {
        let directory = lock(&self.directory);
        Ok(directory
            .organisations
            .get(organisation)
            .into_iter()
            .flatten()
            .filter(|(_, id)| {
                !directory.deleted_repositories.contains_key(id) && !directory.hidden.contains(id)
            })
            .map(|(name, id)| (name.clone(), *id))
            .collect())
    }

    async fn repository_entry(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryEntry, DirectoryError> {
        let directory = lock(&self.directory);
        let id = directory.visible(organisation, repository)?;
        Ok(directory.entry(repository, id))
    }

    async fn repository_entries(
        &self,
        organisation: &OrganisationName,
        after: Option<&RepositoryName>,
        count: usize,
    ) -> Result<Vec<RepositoryEntry>, DirectoryError> {
        let directory = lock(&self.directory);
        Ok(directory
            .organisations
            .get(organisation)
            .into_iter()
            .flatten()
            .filter(|(name, id)| {
                after.is_none_or(|after| *name > after) && directory.is_visible(**id)
            })
            .take(count)
            .map(|(name, id)| directory.entry(name, *id))
            .collect())
    }

    async fn organisations(
        &self,
        after: Option<&OrganisationName>,
        count: usize,
    ) -> Result<Vec<OrganisationName>, DirectoryError> {
        let directory = lock(&self.directory);
        Ok(directory
            .organisations
            .keys()
            .filter(|name| {
                after.is_none_or(|after| *name > after)
                    && !directory.deleted_organisations.contains_key(*name)
            })
            .take(count)
            .cloned()
            .collect())
    }

    async fn live_organisations(
        &self,
        names: &[OrganisationName],
    ) -> Result<Vec<OrganisationName>, DirectoryError> {
        let directory = lock(&self.directory);
        Ok(names
            .iter()
            .filter(|name| {
                directory.organisations.contains_key(*name)
                    && !directory.deleted_organisations.contains_key(*name)
            })
            .cloned()
            .collect())
    }

    async fn names_of(
        &self,
        repository: RepositoryId,
    ) -> Result<Option<(OrganisationName, RepositoryName)>, DirectoryError> {
        let directory = lock(&self.directory);
        if directory.deleted_repositories.contains_key(&repository) {
            return Ok(None);
        }
        Ok(directory.place_of(repository))
    }

    async fn find_deleted_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError> {
        lock(&self.directory).deleted(organisation, repository)
    }

    async fn delete_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        deletion: &Deletion,
    ) -> Result<RepositoryId, DirectoryError> {
        let mut directory = lock(&self.directory);
        let id = directory
            .holder(organisation, repository)
            .filter(|id| {
                !directory.deleted_repositories.contains_key(id) && !directory.hidden.contains(id)
            })
            .ok_or_else(|| {
                DirectoryError::RepositoryNotFound(organisation.clone(), repository.clone())
            })?;
        let tombstone = Tombstone {
            deleted_at: deletion.at,
            with_organisation: false,
        };
        directory.deleted_repositories.insert(id, tombstone);
        directory.record(id, ChangeKind::Deleted);
        self.cancel(&[id]);
        Ok(id)
    }

    async fn undelete_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        _: &ChangedBy,
    ) -> Result<RepositoryId, DirectoryError> {
        let mut directory = lock(&self.directory);
        let id = directory.deleted(organisation, repository)?;
        directory.deleted_repositories.remove(&id);
        directory.record(id, ChangeKind::Created);
        Ok(id)
    }

    async fn delete_organisation(
        &self,
        name: &OrganisationName,
        deletion: &Deletion,
    ) -> Result<Vec<RepositoryId>, DirectoryError> {
        let mut directory = lock(&self.directory);
        if directory.deleted_organisations.contains_key(name) {
            return Err(DirectoryError::OrganisationNotFound(name.clone()));
        }
        let mut live: Vec<RepositoryId> = directory
            .organisations
            .get(name)
            .ok_or_else(|| DirectoryError::OrganisationNotFound(name.clone()))?
            .values()
            .copied()
            .filter(|id| {
                !directory.deleted_repositories.contains_key(id) && !directory.hidden.contains(id)
            })
            .collect();
        live.sort_unstable();
        directory
            .deleted_organisations
            .insert(name.clone(), deletion.at);
        for &id in &live {
            let tombstone = Tombstone {
                deleted_at: deletion.at,
                with_organisation: true,
            };
            directory.deleted_repositories.insert(id, tombstone);
            directory.record(id, ChangeKind::Deleted);
        }
        self.cancel(&live);
        Ok(live)
    }

    async fn undelete_organisation(
        &self,
        name: &OrganisationName,
        _: &ChangedBy,
    ) -> Result<Vec<RepositoryId>, DirectoryError> {
        let mut directory = lock(&self.directory);
        if directory.organisation_leases.contains_key(name)
            || directory.deleted_organisations.remove(name).is_none()
        {
            return Err(DirectoryError::OrganisationNotFound(name.clone()));
        }
        let mut restored: Vec<RepositoryId> = directory
            .organisations
            .get(name)
            .into_iter()
            .flat_map(BTreeMap::values)
            .copied()
            .filter(|id| {
                directory
                    .deleted_repositories
                    .get(id)
                    .is_some_and(|tombstone| tombstone.with_organisation)
            })
            .collect();
        restored.sort_unstable();
        for &id in &restored {
            directory.deleted_repositories.remove(&id);
            directory.record(id, ChangeKind::Created);
        }
        Ok(restored)
    }
}

/// The installation a [`MemoryRepositoryDirectory`] records: its own value, the highest id it
/// has numbered a repository with, and the stamps of its store's mark.
pub struct MemoryInstallation {
    directory: Arc<Mutex<Directory>>,
}

/// What a [`MemoryInstallation`] recorded at one point, to restore its directory to, or to give
/// another directory as a copy of the database would.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct MemoryInstallationRecord {
    recorded: Recorded,
}

impl MemoryInstallation {
    /// What the installation records now.
    #[must_use]
    pub fn snapshot(&self) -> MemoryInstallationRecord {
        MemoryInstallationRecord {
            recorded: lock(&self.directory).recorded(),
        }
    }

    /// Records the value and the stamps `record` holds in place of the installation's own, as a
    /// database restored to that point, or a copy of the one `record` was taken from, would. The
    /// repositories are left, and their numbering is raised to `record`'s where it is below.
    pub fn restore(&self, record: &MemoryInstallationRecord) {
        let mut directory = lock(&self.directory);
        let recorded = &record.recorded;
        directory.installation.id.clone_from(&recorded.id);
        directory.installation.stamp = recorded.stamp;
        directory.installation.next = recorded.next;
        directory.repositories = directory.repositories.max(recorded.highest_repository);
    }
}

impl Directory {
    fn recorded(&self) -> Recorded {
        Recorded {
            id: self.installation.id.clone(),
            highest_repository: self.repositories,
            stamp: self.installation.stamp,
            next: self.installation.next,
        }
    }
}

#[async_trait::async_trait]
impl app::port::driven::organisation::ownership::Installation for MemoryInstallation {
    async fn begin(&self) -> Result<Box<dyn InstallationCheck>, OwnershipError> {
        let checks = Arc::clone(&lock(&self.directory).installation.checks);
        Ok(Box::new(MemoryCheck {
            directory: Arc::clone(&self.directory),
            _held: checks.lock_owned().await,
        }))
    }
}

/// One check of a [`MemoryInstallation`], holding off the others.
struct MemoryCheck {
    directory: Arc<Mutex<Directory>>,
    _held: tokio::sync::OwnedMutexGuard<()>,
}

#[async_trait::async_trait]
impl InstallationCheck for MemoryCheck {
    async fn recorded(&mut self) -> Result<Recorded, OwnershipError> {
        Ok(lock(&self.directory).recorded())
    }

    async fn propose(&mut self, read: Option<Stamp>, next: Stamp) -> Result<bool, OwnershipError> {
        let mut directory = lock(&self.directory);
        if directory.installation.next != read {
            return Ok(false);
        }
        directory.installation.next = Some(next);
        Ok(true)
    }

    async fn settle(&mut self, stamp: Stamp) -> Result<(), OwnershipError> {
        let mut directory = lock(&self.directory);
        if directory.installation.next == Some(stamp) {
            directory.installation.stamp = Some(stamp);
        }
        Ok(())
    }

    async fn skip_repositories(&mut self, highest: u64) -> Result<(), OwnershipError> {
        let mut directory = lock(&self.directory);
        directory.repositories = directory.repositories.max(highest);
        Ok(())
    }
}
