use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use app::domain::source::address::Address;
use app::domain::source::upload::{HeldBy, UploadId};
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::source::content_holds::{
    ContentHolds, ContentHoldsError, GrantedUpload, UploadGrant,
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
            .filter(|(_, grant)| grant.expires_at < before)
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
        }
        Ok(())
    }

    async fn holders(&self, before: i64) -> Result<Vec<(RepositoryId, HeldBy)>, ContentHoldsError> {
        Ok(lock(&self.state)
            .holds
            .iter()
            .filter(|(_, accepted)| **accepted < before)
            .map(|((repository, held_by, _), _)| (*repository, held_by.clone()))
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
        Ok(u64::try_from(held.saturating_sub(state.holds.len())).unwrap_or(u64::MAX))
    }
}
