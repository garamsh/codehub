use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::upload::{HeldBy, RegisteredFileId, UploadId};
use app::port::driven::store::content_holds::{
    ClaimedRegistration, ContentHolds, ContentHoldsError, GrantedUpload, Registered, Registration,
    UploadGrant,
};

use crate::lock;

/// The grants and holds in memory.
#[derive(Default)]
pub struct MemoryContentHolds {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    grants: BTreeMap<(RepositoryId, UploadId), UploadGrant>,
    /// When each holder last accepted each content.
    holds: BTreeMap<(RepositoryId, HeldBy, Address), i64>,
    /// Each holder's registered files, by their chunk lists' addresses.
    registrations: BTreeMap<(RepositoryId, HeldBy, Address), Registering>,
    /// The chunk list whose registration keeps each upload from the sweep, by the upload.
    kept: BTreeMap<(RepositoryId, UploadId), Address>,
    /// The SHA-256 of each whole file stored as chunks, by its chunk list's address.
    file_sha256: BTreeMap<(RepositoryId, Address), [u8; 32]>,
}

impl State {
    /// Whether a pending registration of `held_by` keeps `upload` of `repository`.
    fn keeps(&self, repository: RepositoryId, upload: UploadId, held_by: &HeldBy) -> bool {
        self.kept.get(&(repository, upload)).is_some_and(|list| {
            self.registrations
                .get(&(repository, held_by.clone(), *list))
                .is_some_and(|registering| registering.state == Registered::Pending)
        })
    }
}

/// One registered file as it stands.
struct Registering {
    registration: Registration,
    /// The size its holder last stated.
    size: u64,
    registered_at: i64,
    state: Registered,
    claimed_until: Option<i64>,
    attempt: i64,
}

impl Registering {
    fn claim(&self, repository: RepositoryId) -> ClaimedRegistration {
        ClaimedRegistration {
            repository,
            registration: self.registration.clone(),
            attempt: self.attempt,
        }
    }
}

fn key(claimed: &ClaimedRegistration) -> (RepositoryId, HeldBy, Address) {
    (
        claimed.repository,
        claimed.registration.held_by.clone(),
        claimed.registration.address(),
    )
}

impl MemoryContentHolds {
    /// Forgets the SHA-256 of every file of `repository`, as for files that were named before any
    /// was kept.
    pub fn forget_file_sha256(&self, repository: RepositoryId) {
        lock(&self.state)
            .file_sha256
            .retain(|(of, _), _| *of != repository);
    }
}

#[async_trait::async_trait]
impl ContentHolds for MemoryContentHolds {
    async fn grant(
        &self,
        repository: RepositoryId,
        grants: &[UploadGrant],
    ) -> Result<(), ContentHoldsError> {
        let mut state = lock(&self.state);
        if grants
            .iter()
            .any(|grant| state.grants.contains_key(&(repository, grant.upload)))
        {
            return Err(ContentHoldsError(
                "an upload id is granted already".to_owned(),
            ));
        }
        for grant in grants {
            state
                .grants
                .insert((repository, grant.upload), grant.clone());
        }
        Ok(())
    }

    async fn granted(
        &self,
        repository: RepositoryId,
        held_by: &HeldBy,
        uploads: &[UploadId],
    ) -> Result<Vec<GrantedUpload>, ContentHoldsError> {
        let state = lock(&self.state);
        Ok(uploads
            .iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter_map(|upload| state.grants.get(&(repository, *upload)))
            .filter(|grant| grant.held_by == *held_by)
            .map(|grant| GrantedUpload {
                upload: grant.upload,
                address: grant.address,
                size: grant.size,
            })
            .collect())
    }

    async fn uploads_of(
        &self,
        repository: RepositoryId,
        held_by: &HeldBy,
        addresses: &[Address],
    ) -> Result<Vec<UploadGrant>, ContentHoldsError> {
        let addresses: BTreeSet<&Address> = addresses.iter().collect();
        Ok(lock(&self.state)
            .grants
            .iter()
            .filter(|((of, _), grant)| {
                *of == repository && grant.held_by == *held_by && addresses.contains(&grant.address)
            })
            .map(|(_, grant)| grant.clone())
            .collect())
    }

    async fn hold(
        &self,
        repository: RepositoryId,
        held_by: &HeldBy,
        addresses: &[Address],
        now: i64,
    ) -> Result<(), ContentHoldsError> {
        let mut state = lock(&self.state);
        for address in addresses {
            let accepted = state
                .holds
                .entry((repository, held_by.clone(), *address))
                .or_insert(now);
            *accepted = (*accepted).max(now);
        }
        Ok(())
    }

    async fn held(
        &self,
        repository: RepositoryId,
        held_by: &HeldBy,
        addresses: &[Address],
    ) -> Result<BTreeSet<Address>, ContentHoldsError> {
        let state = lock(&self.state);
        Ok(addresses
            .iter()
            .filter(|address| {
                state
                    .holds
                    .contains_key(&(repository, held_by.clone(), **address))
            })
            .copied()
            .collect())
    }

    async fn holds(&self, repository: RepositoryId) -> Result<Vec<Address>, ContentHoldsError> {
        Ok(lock(&self.state)
            .holds
            .keys()
            .filter(|(of, _, _)| *of == repository)
            .map(|(_, _, address)| *address)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect())
    }

    async fn abandoned(
        &self,
        before: i64,
        limit: usize,
    ) -> Result<Vec<(RepositoryId, UploadId)>, ContentHoldsError> {
        let state = lock(&self.state);
        let mut expired: Vec<(i64, RepositoryId, UploadId)> = state
            .grants
            .iter()
            .filter(|((repository, upload), grant)| {
                grant.expires_at < before && !state.keeps(*repository, *upload, &grant.held_by)
            })
            .map(|((repository, upload), grant)| (grant.expires_at, *repository, *upload))
            .collect();
        expired.sort();
        Ok(expired
            .into_iter()
            .take(limit)
            .map(|(_, repository, upload)| (repository, upload))
            .collect())
    }

    async fn forget(
        &self,
        repository: RepositoryId,
        uploads: &[UploadId],
    ) -> Result<(), ContentHoldsError> {
        let mut state = lock(&self.state);
        for upload in uploads {
            state.grants.remove(&(repository, *upload));
            state.kept.remove(&(repository, *upload));
        }
        Ok(())
    }

    async fn register(
        &self,
        repository: RepositoryId,
        registration: &Registration,
        size: u64,
        found: &Registered,
        kept: &[UploadId],
        now: i64,
    ) -> Result<(RegisteredFileId, Registered), ContentHoldsError> {
        let mut state = lock(&self.state);
        let list = registration.address();
        let key = (repository, registration.held_by.clone(), list);
        // A named file's list is held anew with the registration, so that it outlives the
        // holder's holds no sooner than the registration does.
        let list_held = match state.holds.get_mut(&key) {
            Some(accepted) => {
                *accepted = (*accepted).max(now);
                true
            }
            None => false,
        };
        if !state.registrations.contains_key(&key)
            && state.registrations.iter().any(|((of, _, _), registering)| {
                *of == repository && registering.registration.id == registration.id
            })
        {
            return Err(ContentHoldsError(
                "a registered file's id is given already".to_owned(),
            ));
        }
        let registering = state.registrations.entry(key).or_insert(Registering {
            registration: registration.clone(),
            size,
            registered_at: now,
            state: found.clone(),
            claimed_until: None,
            attempt: 0,
        });
        registering.registered_at = registering.registered_at.max(now);
        let anew = match registering.state {
            Registered::Missing(_) => true,
            Registered::Refused(_) => registering.size != size,
            Registered::Named(_) => !list_held,
            Registered::Pending => false,
        };
        if anew {
            registering.state = found.clone();
            registering.size = size;
            registering.claimed_until = None;
        }
        let answer = (registering.registration.id, registering.state.clone());
        if answer.1 == Registered::Pending {
            for upload in kept {
                let own = state
                    .grants
                    .get(&(repository, *upload))
                    .is_some_and(|grant| grant.held_by == registration.held_by);
                if own {
                    state.kept.insert((repository, *upload), list);
                }
            }
        }
        Ok(answer)
    }

    async fn registration(
        &self,
        repository: RepositoryId,
        id: RegisteredFileId,
    ) -> Result<Option<(HeldBy, Registered)>, ContentHoldsError> {
        Ok(lock(&self.state)
            .registrations
            .iter()
            .find(|((of, _, _), registering)| {
                *of == repository && registering.registration.id == id
            })
            .map(|((_, held_by, _), registering)| (held_by.clone(), registering.state.clone())))
    }

    async fn named(
        &self,
        repository: RepositoryId,
        held_by: &HeldBy,
        lists: &[Address],
    ) -> Result<BTreeSet<Address>, ContentHoldsError> {
        let state = lock(&self.state);
        Ok(lists
            .iter()
            .filter(|list| {
                state
                    .registrations
                    .get(&(repository, held_by.clone(), **list))
                    .is_some_and(|registering| matches!(registering.state, Registered::Named(_)))
            })
            .copied()
            .collect())
    }

    async fn claim_registration(
        &self,
        now: i64,
        until: i64,
    ) -> Result<Option<ClaimedRegistration>, ContentHoldsError> {
        let mut state = lock(&self.state);
        let claimable = state.registrations.iter_mut().find(|(_, registering)| {
            registering.state == Registered::Pending
                && registering
                    .claimed_until
                    .is_none_or(|claimed| claimed < now)
        });
        Ok(claimable.map(|((repository, _, _), registering)| {
            registering.claimed_until = Some(until);
            registering.attempt += 1;
            registering.claim(*repository)
        }))
    }

    async fn renew_registration(
        &self,
        claimed: &ClaimedRegistration,
        until: i64,
    ) -> Result<bool, ContentHoldsError> {
        let mut state = lock(&self.state);
        Ok(match state.registrations.get_mut(&key(claimed)) {
            Some(registering)
                if registering.attempt == claimed.attempt
                    && registering.state == Registered::Pending =>
            {
                registering.claimed_until = Some(until);
                true
            }
            Some(_) | None => false,
        })
    }

    async fn keep_file_sha256(
        &self,
        repository: RepositoryId,
        list: Address,
        sha256: [u8; 32],
    ) -> Result<(), ContentHoldsError> {
        let mut state = lock(&self.state);
        state
            .file_sha256
            .entry((repository, list))
            .or_insert(sha256);
        Ok(())
    }

    async fn file_sha256(
        &self,
        repository: RepositoryId,
        list: Address,
    ) -> Result<Option<[u8; 32]>, ContentHoldsError> {
        let state = lock(&self.state);
        Ok(state.file_sha256.get(&(repository, list)).copied())
    }

    async fn finish_registration(
        &self,
        claimed: &ClaimedRegistration,
        outcome: &Registered,
        until: i64,
    ) -> Result<bool, ContentHoldsError> {
        let mut state = lock(&self.state);
        Ok(match state.registrations.get_mut(&key(claimed)) {
            Some(registering)
                if registering.attempt == claimed.attempt
                    && registering.state == Registered::Pending =>
            {
                registering.state = outcome.clone();
                registering.claimed_until = Some(until);
                true
            }
            Some(_) | None => false,
        })
    }

    async fn holders(&self, before: i64) -> Result<Vec<(RepositoryId, HeldBy)>, ContentHoldsError> {
        let state = lock(&self.state);
        let held = state
            .holds
            .iter()
            .filter(|(_, accepted)| **accepted < before)
            .map(|((repository, held_by, _), _)| (*repository, held_by.clone()));
        let registered = state
            .registrations
            .iter()
            .filter(|(_, registering)| registering.registered_at < before)
            .map(|((repository, held_by, _), _)| (*repository, held_by.clone()));
        Ok(held
            .chain(registered)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect())
    }

    async fn release(
        &self,
        repository: RepositoryId,
        held_by: &HeldBy,
        before: i64,
    ) -> Result<u64, ContentHoldsError> {
        let mut state = lock(&self.state);
        let held = state.holds.len();
        state.holds.retain(|(of, by, _), accepted| {
            !(*of == repository && by == held_by && *accepted < before)
        });
        state.registrations.retain(|(of, by, _), registering| {
            !(*of == repository && by == held_by && registering.registered_at < before)
        });
        Ok(u64::try_from(held.saturating_sub(state.holds.len())).unwrap_or(u64::MAX))
    }
}
