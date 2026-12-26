use std::collections::BTreeMap;
use std::sync::Mutex;

use app::domain::ledger::release::{ReleaseName, ReleaseRef};
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::port::driven::ledger::release_refs::{ReleaseRefs, ReleaseRefsError};

use crate::lock;

/// Release refs in memory.
#[derive(Default)]
pub struct MemoryReleaseRefs {
    refs: Mutex<BTreeMap<(RepositoryId, ReleaseName), ReleaseRef>>,
}

#[async_trait::async_trait]
impl ReleaseRefs for MemoryReleaseRefs {
    async fn list(&self, repository: RepositoryId) -> Result<Vec<ReleaseRef>, ReleaseRefsError> {
        Ok(lock(&self.refs)
            .iter()
            .filter(|((held, _), _)| *held == repository)
            .map(|(_, release)| release.clone())
            .collect())
    }

    async fn get(
        &self,
        repository: RepositoryId,
        name: &ReleaseName,
    ) -> Result<Option<ReleaseRef>, ReleaseRefsError> {
        Ok(lock(&self.refs).get(&(repository, name.clone())).cloned())
    }

    async fn create(
        &self,
        repository: RepositoryId,
        created: &ReleaseRef,
    ) -> Result<(), ReleaseRefsError> {
        let mut refs = lock(&self.refs);
        let key = (repository, created.name.clone());
        if let Some(held) = refs.get(&key) {
            return Err(ReleaseRefsError::Moved {
                current: Some(held.target),
            });
        }
        if let Some((_, held)) = refs
            .keys()
            .find(|(held, name)| *held == repository && name.nests_with(&created.name))
        {
            return Err(ReleaseRefsError::Nested(held.clone()));
        }
        refs.insert(key, created.clone());
        Ok(())
    }

    async fn advance(
        &self,
        repository: RepositoryId,
        expected: &ReleaseRef,
        target: Address,
    ) -> Result<(), ReleaseRefsError> {
        let mut refs = lock(&self.refs);
        match refs.get_mut(&(repository, expected.name.clone())) {
            Some(held) if held == expected => {
                held.target = target;
                Ok(())
            }
            held => Err(ReleaseRefsError::Moved {
                current: held.map(|held| held.target),
            }),
        }
    }

    async fn delete(
        &self,
        repository: RepositoryId,
        name: &ReleaseName,
        expected: Address,
    ) -> Result<(), ReleaseRefsError> {
        let mut refs = lock(&self.refs);
        let key = (repository, name.clone());
        let current = refs.get(&key).map(|held| held.target);
        if current != Some(expected) {
            return Err(ReleaseRefsError::Moved { current });
        }
        refs.remove(&key);
        Ok(())
    }
}
