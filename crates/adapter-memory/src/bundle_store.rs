use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use app::domain::source::address::Address;
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::tenancy::bundle_store::{
    BundleDestination, BundleFile, BundleStore, BundleStoreError,
};

use crate::lock;

/// A bundle layout in memory.
#[derive(Default)]
pub struct MemoryBundleStore {
    files: Mutex<BTreeMap<BundleFile, Vec<u8>>>,
}

impl MemoryBundleStore {
    /// The files written, so that a test can tamper with one and write it back.
    #[must_use]
    pub fn files(&self) -> Vec<(BundleFile, Vec<u8>)> {
        lock(&self.files)
            .iter()
            .map(|(file, bytes)| (*file, bytes.clone()))
            .collect()
    }
}

#[async_trait::async_trait]
impl BundleStore for MemoryBundleStore {
    async fn read(&self, file: BundleFile) -> Result<Option<Vec<u8>>, BundleStoreError> {
        Ok(lock(&self.files).get(&file).cloned())
    }

    async fn write(&self, file: BundleFile, bytes: Vec<u8>) -> Result<(), BundleStoreError> {
        lock(&self.files).insert(file, bytes);
        Ok(())
    }

    async fn blobs(&self) -> Result<Vec<Address>, BundleStoreError> {
        Ok(lock(&self.files)
            .keys()
            .filter_map(|file| match file {
                BundleFile::Blob(digest) => Some(*digest),
                BundleFile::Marker | BundleFile::Index => None,
            })
            .collect())
    }

    async fn remove(&self, file: BundleFile) -> Result<(), BundleStoreError> {
        lock(&self.files).remove(&file);
        Ok(())
    }
}

/// Backup layouts in memory, one per repository, kept for as long as the destination.
#[derive(Default)]
pub struct MemoryBundleDestination {
    layouts: Mutex<BTreeMap<RepositoryId, Arc<MemoryBundleStore>>>,
}

impl MemoryBundleDestination {
    /// The layout of `repository`, so that a test can read it.
    #[must_use]
    pub fn of(&self, repository: RepositoryId) -> Arc<MemoryBundleStore> {
        Arc::clone(lock(&self.layouts).entry(repository).or_default())
    }
}

impl BundleDestination for MemoryBundleDestination {
    fn layout(&self, repository: RepositoryId) -> Arc<dyn BundleStore> {
        self.of(repository)
    }
}
