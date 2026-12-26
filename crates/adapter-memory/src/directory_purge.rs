use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use app::domain::organisation::name::OrganisationName;
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::organisation::directory_purge::{
    Claim, ClaimToken, Condemned, DirectoryPurge, DirectoryPurgeError, DueBefore,
};

use crate::lock;
use crate::repository_directory::{Directory, PurgeLease};

/// The clock a [`MemoryDirectoryPurge`] renews claims by, in seconds since the Unix epoch.
pub type DirectoryClock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// The purge of a [`MemoryRepositoryDirectory`](crate::MemoryRepositoryDirectory)'s deletions.
/// The other stores in memory are apart from it, so it holds no rows beyond the directory's own.
/// It renews a claim by its own clock, as a database does by its own.
pub struct MemoryDirectoryPurge {
    directory: Arc<Mutex<Directory>>,
    clock: DirectoryClock,
}

impl MemoryDirectoryPurge {
    pub(crate) fn new(directory: Arc<Mutex<Directory>>) -> Self {
        Self {
            directory,
            clock: Arc::new(system_now),
        }
    }

    /// This purge, renewing claims by `clock` in place of the system's.
    #[must_use]
    pub fn with_clock(self, clock: DirectoryClock) -> Self {
        Self { clock, ..self }
    }
}

/// The system's clock in seconds since the Unix epoch; 0 before it.
fn system_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_secs()).ok())
        .unwrap_or(0)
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
                    let (since, ends_undeletion) = match self.deleted_repositories.get(&repository)
                    {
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
                    let held = self.repository_leases.get(&repository);
                    let looked = held.and_then(|held| held.looked);
                    if looked.is_some_and(|at| at > due.looked) {
                        return None;
                    }
                    Some(Due {
                        lease: held.map(|held| held.until),
                        since,
                        repository,
                        organisation: organisation.clone(),
                        condemned: Condemned::Repository {
                            repository,
                            organisation: organisation.clone(),
                            name: name.clone(),
                            looked: looked.is_some(),
                        },
                        ends_undeletion,
                    })
                })
            })
    }

    /// A lease until `until` under a token of its own.
    fn lease(&mut self, until: i64) -> (ClaimToken, PurgeLease) {
        self.purge_claims = self.purge_claims.saturating_add(1);
        let token = ClaimToken::new(self.purge_claims);
        let lease = PurgeLease {
            until,
            token: Some(token),
            looked: None,
        };
        (token, lease)
    }

    /// What holds the condemned, where `token` is its claim's.
    fn held(
        &mut self,
        condemned: &Condemned,
        token: ClaimToken,
    ) -> Result<&mut PurgeLease, DirectoryPurgeError> {
        match condemned {
            Condemned::Repository { repository, .. } => self.repository_leases.get_mut(repository),
            Condemned::Organisation(organisation) => self.organisation_leases.get_mut(organisation),
        }
        .filter(|held| held.token == Some(token))
        .ok_or(DirectoryPurgeError::Lost)
    }

    fn holds_repository(
        &self,
        repository: RepositoryId,
        token: ClaimToken,
    ) -> Result<(), DirectoryPurgeError> {
        match self.repository_leases.get(&repository) {
            Some(held) if held.token == Some(token) => Ok(()),
            Some(_) | None => Err(DirectoryPurgeError::Lost),
        }
    }

    fn claim_repository(&mut self, due: DueBefore, now: i64, lease: i64) -> Option<Claim> {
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
                .or_insert(PurgeLease {
                    until: now,
                    token: None,
                    looked: None,
                });
        }
        let (token, mut lease) = self.lease(now.saturating_add(lease));
        lease.looked = self
            .repository_leases
            .get(&claimed.repository)
            .and_then(|held| held.looked);
        self.repository_leases.insert(claimed.repository, lease);
        Some(Claim {
            condemned: claimed.condemned,
            token,
        })
    }

    fn claim_organisation(&mut self, deleted_before: i64, now: i64, lease: i64) -> Option<Claim> {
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
                let held = self.organisation_leases.get(name).map(|held| held.until);
                (held, deleted_at, name)
            })
            .filter(|(held, _, _)| held.is_none_or(|until| until <= now))
            .min()?;
        let name = name.clone();
        let (token, lease) = self.lease(now.saturating_add(lease));
        self.organisation_leases.insert(name.clone(), lease);
        Some(Claim {
            condemned: Condemned::Organisation(name),
            token,
        })
    }
}

#[async_trait::async_trait]
impl DirectoryPurge for MemoryDirectoryPurge {
    async fn claim(
        &self,
        due: DueBefore,
        now: i64,
        lease: i64,
    ) -> Result<Option<Claim>, DirectoryPurgeError> {
        let mut directory = lock(&self.directory);
        let claimed = directory.claim_repository(due, now, lease);
        Ok(claimed.or_else(|| directory.claim_organisation(due.deletion, now, lease)))
    }

    async fn renew(&self, claim: &Claim, lease: i64) -> Result<(), DirectoryPurgeError> {
        let until = (self.clock)().saturating_add(lease);
        lock(&self.directory)
            .held(&claim.condemned, claim.token)?
            .until = until;
        Ok(())
    }

    async fn remove_rows(
        &self,
        repository: RepositoryId,
        token: ClaimToken,
    ) -> Result<u64, DirectoryPurgeError> {
        lock(&self.directory).holds_repository(repository, token)?;
        Ok(0)
    }

    async fn record_look(
        &self,
        repository: RepositoryId,
        token: ClaimToken,
        now: i64,
    ) -> Result<(), DirectoryPurgeError> {
        let mut directory = lock(&self.directory);
        directory.holds_repository(repository, token)?;
        if let Some(held) = directory.repository_leases.get_mut(&repository) {
            held.looked = Some(now);
            held.until = now;
        }
        Ok(())
    }

    async fn remove_repository(
        &self,
        repository: RepositoryId,
        token: ClaimToken,
    ) -> Result<(), DirectoryPurgeError> {
        let mut directory = lock(&self.directory);
        directory.holds_repository(repository, token)?;
        for held in directory.organisations.values_mut() {
            held.retain(|_, id| *id != repository);
        }
        directory.deleted_repositories.remove(&repository);
        directory.hidden.remove(&repository);
        directory.import_progress.remove(&repository);
        directory.repository_leases.remove(&repository);
        Ok(())
    }

    async fn remove_organisation(
        &self,
        organisation: &OrganisationName,
        token: ClaimToken,
    ) -> Result<(), DirectoryPurgeError> {
        let mut directory = lock(&self.directory);
        let held = directory.organisation_leases.get(organisation);
        if held.and_then(|held| held.token) != Some(token) {
            return Err(DirectoryPurgeError::Lost);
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
