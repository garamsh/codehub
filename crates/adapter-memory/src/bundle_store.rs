use std::collections::BTreeMap;
use std::sync::Mutex;

use app::port::driven::tenancy::bundle_store::{BundleFile, BundleStore, BundleStoreError};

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
}
