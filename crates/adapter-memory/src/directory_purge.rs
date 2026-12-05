use std::sync::{Arc, Mutex};

use app::domain::name::OrganisationName;
use app::domain::repository::RepositoryId;
use app::port::driven::directory_purge::{
    Condemned, DirectoryPurge, DirectoryPurgeError, DueBefore,
};

use crate::lock;
use crate::repository_directory::Directory;

/// The purge of a [`MemoryRepositoryDirectory`](crate::MemoryRepositoryDirectory)'s deletions.
/// The other stores in memory are apart from it, so it holds no rows beyond the directory's own.
pub struct MemoryDirectoryPurge {
    directory: Arc<Mutex<Directory>>,
}

impl MemoryDirectoryPurge {
    pub(crate) fn new(directory: Arc<Mutex<Directory>>) -> Self {
        Self { directory }
    }
}

/// A repository whose purge is due: when its claim lapses, since when it has been due, and what a
/// claim of it covers.
struct Due {
    lease: Option<i64>,
    since: i64,
    repository: RepositoryId,
    organisation: OrganisationName,
    condemned: Condemned,
    ends_undeletion: bool,
}

impl Directory {
    /// The repositories whose purge is due, whether or not a claim holds them.
    fn due_repositories(&self, due: DueBefore) -> impl Iterator<Item = Due> + '_ {
        self.organisations
            .iter()
            .flat_map(move |(organisation, repositories)| {
                let gone = self
                    .deleted_organisations
                    .get(organisation)
                    .copied()
                    .filter(|at| *at <= due.deletion);
                repositories.iter().filter_map(move |(name, &repository)| {
                    let (since, ends_undeletion) =
                        match self.deleted_repositories.get(&repository) {
                            Some(tombstone) if tombstone.deleted_at <= due.deletion => {
                                (tombstone.deleted_at, tombstone.with_organisation)
                            }
                            None if self.hidden.contains(&repository) => match gone {
                                Some(at) => (at, true),
                                None => {
                                    let progressed = *self.import_progress.get(&repository)?;
                                    if progressed > due.import_progress {
                                        return None;
                                    }
                                    (progressed, false)
                                }
                            },
                            Some(_) | None => return None,
                        };
                    Some(Due {
                        lease: self.repository_leases.get(&repository).copied(),
                        since,
                        repository,
                        organisation: organisation.clone(),
                        condemned: Condemned::Repository {
                            repository,
                            organisation: organisation.clone(),
                            name: name.clone(),
                        },
                        ends_undeletion,
                    })
                })
            })
    }

    fn claim_repository(&mut self, due: DueBefore, now: i64, lease: i64) -> Option<Condemned> {
        let claimed = self
            .due_repositories(due)
            .filter(|found| found.lease.is_none_or(|until| until <= now))
            .min_by_key(|found| (found.lease, found.since, found.repository))?;
        if claimed.ends_undeletion
            && self
                .deleted_organisations
                .contains_key(&claimed.organisation)
        {
            self.organisation_leases
                .entry(claimed.organisation)
                .or_insert(now);
        }
        self.repository_leases
            .insert(claimed.repository, now.saturating_add(lease));
        Some(claimed.condemned)
    }

    fn claim_organisation(
        &mut self,
        deleted_before: i64,
        now: i64,
        lease: i64,
    ) -> Option<Condemned> {
        let (_, _, name) = self
            .deleted_organisations
            .iter()
            .filter(|(name, deleted_at)| {
                **deleted_at <= deleted_before
                    && self
                        .organisations
                        .get(*name)
                        .is_none_or(|held| held.is_empty())
            })
            .map(|(name, &deleted_at)| {
                let held = self.organisation_leases.get(name).copied();
                (held, deleted_at, name)
            })
            .filter(|(held, _, _)| held.is_none_or(|until| until <= now))
            .min()?;
        let name = name.clone();
        self.organisation_leases
            .insert(name.clone(), now.saturating_add(lease));
        Some(Condemned::Organisation(name))
    }
}

#[async_trait::async_trait]
impl DirectoryPurge for MemoryDirectoryPurge {
    async fn claim(
        &self,
        due: DueBefore,
        now: i64,
        lease: i64,
    ) -> Result<Option<Condemned>, DirectoryPurgeError> {
        let mut directory = lock(&self.directory);
        let claimed = directory.claim_repository(due, now, lease);
        Ok(claimed.or_else(|| directory.claim_organisation(due.deletion, now, lease)))
    }

    async fn renew(&self, condemned: &Condemned, until: i64) -> Result<(), DirectoryPurgeError> {
        let mut directory = lock(&self.directory);
        match condemned {
            Condemned::Repository { repository, .. } => {
                if let Some(held) = directory.repository_leases.get_mut(repository) {
                    *held = until;
                }
            }
            Condemned::Organisation(organisation) => {
                if let Some(held) = directory.organisation_leases.get_mut(organisation) {
                    *held = until;
                }
            }
        }
        Ok(())
    }

    async fn remove_rows(&self, _repository: RepositoryId) -> Result<u64, DirectoryPurgeError> {
        Ok(0)
    }

    async fn remove_repository(&self, repository: RepositoryId) -> Result<(), DirectoryPurgeError> {
        let mut directory = lock(&self.directory);
        let removable = directory.deleted_repositories.contains_key(&repository)
            || (directory.hidden.contains(&repository)
                && directory.repository_leases.contains_key(&repository));
        if removable {
            for held in directory.organisations.values_mut() {
                held.retain(|_, id| *id != repository);
            }
            directory.deleted_repositories.remove(&repository);
            directory.hidden.remove(&repository);
            directory.import_progress.remove(&repository);
            directory.repository_leases.remove(&repository);
        }
        Ok(())
    }

    async fn remove_organisation(
        &self,
        organisation: &OrganisationName,
    ) -> Result<(), DirectoryPurgeError> {
        let mut directory = lock(&self.directory);
        if !directory.deleted_organisations.contains_key(organisation) {
            return Ok(());
        }
        let holds = directory
            .organisations
            .get(organisation)
            .is_some_and(|held| !held.is_empty());
        if holds {
            return Err(DirectoryPurgeError::Backend(format!(
                "the organisation {organisation} still holds a repository"
            )));
        }
        directory.organisations.remove(organisation);
        directory.deleted_organisations.remove(organisation);
        directory.organisation_leases.remove(organisation);
        Ok(())
    }
}
