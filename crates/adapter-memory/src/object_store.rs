use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use app::domain::source::address::Address;
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::source::object_store::{
    Grant, GrantMethod, ObjectStore, ObjectStoreError, Written,
};

use crate::lock;

/// How long a grant lasts, in seconds.
const GRANT_LIFETIME: i64 = 900;

/// An object store in memory. Its grants are `memory://` URLs no client can reach: a test that
/// stands in for the client puts the bytes with [`ObjectStore::put`].
#[derive(Default)]
pub struct MemoryObjectStore {
    objects: Mutex<BTreeMap<(RepositoryId, Address), Held>>,
}

/// An object and when it was last written, in seconds since 1970-01-01T00:00:00Z.
struct Held {
    bytes: Vec<u8>,
    written_at: i64,
}

impl MemoryObjectStore {
    /// Says that `repository`'s object at `address` was last written at `written_at`, as a store
    /// whose objects aged would; does nothing where the object is not held.
    pub fn written_at(&self, repository: RepositoryId, address: Address, written_at: i64) {
        if let Some(held) = lock(&self.objects).get_mut(&(repository, address)) {
            held.written_at = written_at;
        }
    }
}

/// Seconds since 1970-01-01T00:00:00Z.
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

fn grant(
    repository: RepositoryId,
    address: Address,
    method: GrantMethod,
    headers: Vec<(String, String)>,
) -> Grant {
    Grant {
        url: format!("memory://{repository}/{address}"),
        method,
        headers,
        expires_at: now().saturating_add(GRANT_LIFETIME),
    }
}

#[async_trait::async_trait]
impl ObjectStore for MemoryObjectStore {
    async fn put(
        &self,
        repository: RepositoryId,
        bytes: Vec<u8>,
    ) -> Result<Address, ObjectStoreError> {
        let address = Address::of(&bytes);
        lock(&self.objects).insert(
            (repository, address),
            Held {
                bytes,
                written_at: now(),
            },
        );
        Ok(address)
    }

    async fn get(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<Vec<u8>, ObjectStoreError> {
        lock(&self.objects)
            .get(&(repository, address))
            .map(|held| held.bytes.clone())
            .ok_or(ObjectStoreError::NotFound(address))
    }

    async fn size(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<u64, ObjectStoreError> {
        lock(&self.objects)
            .get(&(repository, address))
            .map(|held| u64::try_from(held.bytes.len()).unwrap_or(u64::MAX))
            .ok_or(ObjectStoreError::NotFound(address))
    }

    async fn exists(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<bool, ObjectStoreError> {
        Ok(lock(&self.objects).contains_key(&(repository, address)))
    }

    async fn upload_grant(
        &self,
        repository: RepositoryId,
        address: Address,
        size: u64,
    ) -> Result<Grant, ObjectStoreError> {
        Ok(grant(
            repository,
            address,
            GrantMethod::Put,
            vec![("content-length".to_owned(), size.to_string())],
        ))
    }

    async fn download_grant(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<Grant, ObjectStoreError> {
        Ok(grant(repository, address, GrantMethod::Get, Vec::new()))
    }

    async fn remove_batch(&self, repository: RepositoryId) -> Result<u64, ObjectStoreError> {
        let mut objects = lock(&self.objects);
        let held = objects.len();
        objects.retain(|(owner, _), _| *owner != repository);
        Ok(u64::try_from(held.saturating_sub(objects.len())).unwrap_or(u64::MAX))
    }

    async fn written(
        &self,
        repository: RepositoryId,
        after: Option<Address>,
        limit: usize,
    ) -> Result<Vec<Written>, ObjectStoreError> {
        Ok(lock(&self.objects)
            .iter()
            .filter(|((owner, address), _)| {
                *owner == repository && after.is_none_or(|after| *address > after)
            })
            .take(limit)
            .map(|((_, address), held)| Written {
                address: *address,
                written_at: held.written_at,
            })
            .collect())
    }

    async fn remove(
        &self,
        repository: RepositoryId,
        addresses: &[Address],
    ) -> Result<(), ObjectStoreError> {
        let mut objects = lock(&self.objects);
        for address in addresses {
            objects.remove(&(repository, *address));
        }
        Ok(())
    }
}
