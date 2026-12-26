use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use app::domain::organisation::repository::RepositoryId;
use app::port::driven::organisation::bundle_store::{
    BundleDestination, BundleFile, BundleStore, BundleStoreError, StoredBlob,
};

use crate::lock;

/// A bundle layout in memory. Each write is stamped with the store's clock, which a test sets;
/// it starts at 0, so what a test writes without setting it reads as written long ago.
#[derive(Default)]
pub struct MemoryBundleStore {
    files: Mutex<BTreeMap<BundleFile, (Vec<u8>, i64)>>,
    clock: Mutex<i64>,
}

impl MemoryBundleStore {
    /// Stamps the writes from now on as made at `now`.
    pub fn write_at(&self, now: i64) {
        *lock(&self.clock) = now;
    }

    /// The files written, so that a test can tamper with one and write it back.
    #[must_use]
    pub fn files(&self) -> Vec<(BundleFile, Vec<u8>)> {
        lock(&self.files)
            .iter()
            .map(|(file, (bytes, _))| (*file, bytes.clone()))
            .collect()
    }
}

#[async_trait::async_trait]
impl BundleStore for MemoryBundleStore {
    async fn read(&self, file: BundleFile) -> Result<Option<Vec<u8>>, BundleStoreError> {
        Ok(lock(&self.files).get(&file).map(|(bytes, _)| bytes.clone()))
    }

    async fn write(&self, file: BundleFile, bytes: Vec<u8>) -> Result<(), BundleStoreError> {
        let now = *lock(&self.clock);
        lock(&self.files).insert(file, (bytes, now));
        Ok(())
    }

    async fn replace(
        &self,
        file: BundleFile,
        expected: Option<&[u8]>,
        bytes: Vec<u8>,
    ) -> Result<bool, BundleStoreError> {
        let now = *lock(&self.clock);
        let mut files = lock(&self.files);
        if files.get(&file).map(|(held, _)| held.as_slice()) != expected {
            return Ok(false);
        }
        files.insert(file, (bytes, now));
        Ok(true)
    }

    async fn blobs(&self) -> Result<Vec<StoredBlob>, BundleStoreError> {
        Ok(lock(&self.files)
            .iter()
            .filter_map(|(file, (_, written))| match file {
                BundleFile::Blob(digest) => Some(StoredBlob {
                    digest: *digest,
                    written: *written,
                }),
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
