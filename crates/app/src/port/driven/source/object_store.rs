//! The object store: each repository's immutable blobs, held by content address and moved by
//! grants the client uses directly (ADR 0015).

use std::fmt;

use crate::domain::source::address::Address;
use crate::domain::tenancy::repository::RepositoryId;

/// The method a grant's holder sends.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GrantMethod {
    /// Reads the object.
    Get,
    /// Writes the object.
    Put,
}

/// Permission, until it expires, to move one object's bytes directly to or from the store.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Grant {
    /// Where to send the request.
    pub url: String,
    /// The method to send it with.
    pub method: GrantMethod,
    /// The headers to send with it, by name and value.
    pub headers: Vec<(String, String)>,
    /// When the grant stops working, in seconds since 1970-01-01T00:00:00Z.
    pub expires_at: i64,
}

/// Holds each repository's blobs, each under the address of its bytes.
#[async_trait::async_trait]
pub trait ObjectStore: Send + Sync {
    /// Stores `bytes` and returns their address.
    ///
    /// # Errors
    ///
    /// The store's [`ObjectStoreError`].
    async fn put(
        &self,
        repository: RepositoryId,
        bytes: Vec<u8>,
    ) -> Result<Address, ObjectStoreError>;

    /// The bytes stored under `address`.
    ///
    /// # Errors
    ///
    /// [`ObjectStoreError::NotFound`] where nothing is stored under `address`.
    async fn get(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<Vec<u8>, ObjectStoreError>;

    /// The size in bytes of the object stored under `address`, answered without its bytes.
    ///
    /// # Errors
    ///
    /// [`ObjectStoreError::NotFound`] where nothing is stored under `address`.
    async fn size(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<u64, ObjectStoreError>;

    /// Whether an object is stored under `address`.
    ///
    /// # Errors
    ///
    /// The store's [`ObjectStoreError`].
    async fn exists(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<bool, ObjectStoreError>;

    /// A grant to upload the `size` bytes stored under `address`. The store takes bytes only of
    /// that size.
    ///
    /// # Errors
    ///
    /// The store's [`ObjectStoreError`].
    async fn upload_grant(
        &self,
        repository: RepositoryId,
        address: Address,
        size: u64,
    ) -> Result<Grant, ObjectStoreError>;

    /// A grant to download the bytes stored under `address`. It does not check that they exist.
    ///
    /// # Errors
    ///
    /// The store's [`ObjectStoreError`].
    async fn download_grant(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<Grant, ObjectStoreError>;

    /// Removes a bounded number of the repository's objects, for its purge, and returns how
    /// many; 0 once none is left.
    ///
    /// # Errors
    ///
    /// The store's [`ObjectStoreError`].
    async fn remove_batch(&self, repository: RepositoryId) -> Result<u64, ObjectStoreError>;

    /// Up to `limit` of the repository's objects, by address from the first after `after`, each
    /// with when it was last written; only the objects held under the repository's content
    /// addresses, never another key of the store (ADR 0083).
    ///
    /// # Errors
    ///
    /// The store's [`ObjectStoreError`].
    async fn written(
        &self,
        repository: RepositoryId,
        after: Option<Address>,
        limit: usize,
    ) -> Result<Vec<Written>, ObjectStoreError>;

    /// Removes the repository's objects at `addresses`; one that is not held is passed over.
    ///
    /// # Errors
    ///
    /// The store's [`ObjectStoreError`].
    async fn remove(
        &self,
        repository: RepositoryId,
        addresses: &[Address],
    ) -> Result<(), ObjectStoreError>;
}

/// An object as [`ObjectStore::written`] lists it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Written {
    /// Its address.
    pub address: Address,
    /// When it was last written, in seconds since 1970-01-01T00:00:00Z.
    pub written_at: i64,
}

/// Why the object store did not answer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ObjectStoreError {
    /// Nothing is stored under the address.
    NotFound(Address),
    /// The store's backend failed; carries a description.
    Backend(String),
}

impl fmt::Display for ObjectStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(address) => write!(f, "no object {address}"),
            Self::Backend(description) => write!(f, "object store failed: {description}"),
        }
    }
}

impl std::error::Error for ObjectStoreError {}
