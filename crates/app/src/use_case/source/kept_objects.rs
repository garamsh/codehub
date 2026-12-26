//! The object store as the services write to it: an object the server makes itself, such as a
//! merged file or an output tree, is kept from collection before it is written (ADR 0083). Where a
//! sweep has claimed the object at its address, the write is refused until the sweep has deleted
//! it, since the deletion would otherwise remove what the write left.

use std::sync::Arc;

use crate::domain::source::address::Address;
use crate::domain::tenancy::repository::RepositoryId;
use crate::port::driven::source::collection_marks::CollectionMarks;
use crate::port::driven::source::object_store::{
    Grant, Holder, ObjectStore, ObjectStoreError, Written,
};
use crate::use_case::source::stored_file::keep;

/// `objects`, whose writes are kept from collection by `marks`.
pub(crate) struct KeptObjects {
    pub(crate) objects: Arc<dyn ObjectStore>,
    pub(crate) marks: Arc<dyn CollectionMarks>,
}

#[async_trait::async_trait]
impl ObjectStore for KeptObjects {
    async fn put(
        &self,
        repository: RepositoryId,
        bytes: Vec<u8>,
    ) -> Result<Address, ObjectStoreError> {
        let address = Address::of(&bytes);
        if keep(&*self.marks, repository, &[address]).await?.is_some() {
            return Err(ObjectStoreError::Backend(format!(
                "object {address} is being collected; try again"
            )));
        }
        self.objects.put(repository, bytes).await
    }

    async fn get(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<Vec<u8>, ObjectStoreError> {
        self.objects.get(repository, address).await
    }

    async fn size(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<u64, ObjectStoreError> {
        self.objects.size(repository, address).await
    }

    async fn exists(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<bool, ObjectStoreError> {
        self.objects.exists(repository, address).await
    }

    async fn upload_grant(
        &self,
        repository: RepositoryId,
        address: Address,
        size: u64,
        holder: Holder,
    ) -> Result<Grant, ObjectStoreError> {
        self.objects
            .upload_grant(repository, address, size, holder)
            .await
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

    async fn remove_batch(&self, repository: RepositoryId) -> Result<u64, ObjectStoreError> {
        self.objects.remove_batch(repository).await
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
        repository: RepositoryId,
        addresses: &[Address],
    ) -> Result<(), ObjectStoreError> {
        self.objects.remove(repository, addresses).await
    }
}
