//! The object store as a request that only reads uses it: what the request makes on the way, such
//! as the merge of a file both sides changed, is held until the request ends and never stored, so
//! that reading adds no object to the repository.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::port::driven::store::object_store::{
    Grant, Holder, ObjectStore, ObjectStoreError, Written,
};

/// `objects`, whose writes are held here and whose removals do nothing.
pub(crate) struct DiscardingObjects {
    objects: Arc<dyn ObjectStore>,
    held: Mutex<BTreeMap<(RepositoryId, Address), Vec<u8>>>,
}

impl DiscardingObjects {
    /// `objects`, holding nothing yet.
    pub(crate) fn over(objects: Arc<dyn ObjectStore>) -> Self {
        Self {
            objects,
            held: Mutex::new(BTreeMap::new()),
        }
    }

    fn held(&self) -> MutexGuard<'_, BTreeMap<(RepositoryId, Address), Vec<u8>>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait::async_trait]
impl ObjectStore for DiscardingObjects {
    async fn put(
        &self,
        repository: RepositoryId,
        bytes: Vec<u8>,
    ) -> Result<Address, ObjectStoreError> {
        let address = Address::of(&bytes);
        self.held().insert((repository, address), bytes);
        Ok(address)
    }

    async fn get(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<Vec<u8>, ObjectStoreError> {
        if let Some(bytes) = self.held().get(&(repository, address)) {
            return Ok(bytes.clone());
        }
        self.objects.get(repository, address).await
    }

    async fn size(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<u64, ObjectStoreError> {
        if let Some(bytes) = self.held().get(&(repository, address)) {
            return Ok(bytes.len() as u64);
        }
        self.objects.size(repository, address).await
    }

    async fn exists(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<bool, ObjectStoreError> {
        if self.held().contains_key(&(repository, address)) {
            return Ok(true);
        }
        self.objects.exists(repository, address).await
    }

    async fn download_grant(
        &self,
        repository: RepositoryId,
        address: Address,
        holder: Holder,
    ) -> Result<Grant, ObjectStoreError> {
        self.objects
            .download_grant(repository, address, holder)
            .await
    }

    async fn remove_batch(&self, _repository: RepositoryId) -> Result<u64, ObjectStoreError> {
        Ok(0)
    }

    async fn written(
        &self,
        repository: RepositoryId,
        after: Option<Address>,
        limit: usize,
    ) -> Result<Vec<Written>, ObjectStoreError> {
        self.objects.written(repository, after, limit).await
    }

    async fn remove(
        &self,
        _repository: RepositoryId,
        _addresses: &[Address],
    ) -> Result<(), ObjectStoreError> {
        Ok(())
    }
}
