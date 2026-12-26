use std::collections::BTreeMap;
use std::sync::Mutex;

use app::domain::organisation::repository::RepositoryId;
use app::domain::registry::package::TarballDigest;
use app::port::driven::registry::package_tarballs::{PackageTarballs, PackageTarballsError};

use crate::lock;

/// Package tarballs in memory.
#[derive(Default)]
pub struct MemoryPackageTarballs {
    tarballs: Mutex<BTreeMap<(RepositoryId, TarballDigest), Vec<u8>>>,
}

impl MemoryPackageTarballs {
    /// How many tarballs `repository` holds.
    #[must_use]
    pub fn count(&self, repository: RepositoryId) -> usize {
        lock(&self.tarballs)
            .keys()
            .filter(|(owner, _)| *owner == repository)
            .count()
    }
}

#[async_trait::async_trait]
impl PackageTarballs for MemoryPackageTarballs {
    async fn put(
        &self,
        repository: RepositoryId,
        digest: &TarballDigest,
        bytes: Vec<u8>,
    ) -> Result<(), PackageTarballsError> {
        lock(&self.tarballs).insert((repository, *digest), bytes);
        Ok(())
    }

    async fn get(
        &self,
        repository: RepositoryId,
        digest: &TarballDigest,
    ) -> Result<Vec<u8>, PackageTarballsError> {
        lock(&self.tarballs)
            .get(&(repository, *digest))
            .cloned()
            .ok_or(PackageTarballsError::NotFound)
    }

    async fn remove_batch(&self, repository: RepositoryId) -> Result<u64, PackageTarballsError> {
        let mut tarballs = lock(&self.tarballs);
        let held = tarballs.len();
        tarballs.retain(|(owner, _), _| *owner != repository);
        Ok(u64::try_from(held.saturating_sub(tarballs.len())).unwrap_or(u64::MAX))
    }
}
