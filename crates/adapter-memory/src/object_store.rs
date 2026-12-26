use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use app::domain::source::address::Address;
use app::domain::source::upload::UploadId;
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::source::incoming_uploads::{IncomingUploads, IncomingUploadsError};
use app::port::driven::source::object_store::{
    Grant, GrantMethod, Holder, ObjectStore, ObjectStoreError, Written,
};

use app::port::driven::tenancy::ownership::{
    MarkVersion, Marked, OwnershipError, StoreMark, StoreMarker,
};

use crate::lock;

/// How long a grant lasts, in seconds.
const GRANT_LIFETIME: i64 = 900;

/// An object store in memory. Its grants are `memory://` URLs no client can reach, whose host
/// names the holder they were given to, `client` or `job`, as a store's two addresses would: a test
/// that stands in for the client puts the bytes with [`ObjectStore::put`], or with
/// [`MemoryObjectStore::arrive`] for an upload to its own key.
#[derive(Default)]
pub struct MemoryObjectStore {
    objects: Arc<Mutex<BTreeMap<(RepositoryId, Address), Held>>>,
    incoming: Arc<Mutex<Uploads>>,
    mark: Arc<Mutex<Option<(Slot, u64)>>>,
}

/// The uploads not yet accepted, each under its own key.
type Uploads = BTreeMap<(RepositoryId, UploadId), Vec<u8>>;

/// An object and when it was last written, in seconds since 1970-01-01T00:00:00Z.
struct Held {
    bytes: Vec<u8>,
    written_at: i64,
}

impl MemoryObjectStore {
    /// The mark in this store, which takes its objects for what it holds besides the mark. Every
    /// marker of one store reads and writes the same mark.
    #[must_use]
    pub fn marker(&self) -> MemoryStoreMarker {
        MemoryStoreMarker {
            objects: Arc::clone(&self.objects),
            incoming: Arc::clone(&self.incoming),
            mark: Arc::clone(&self.mark),
        }
    }

    /// Stores `bytes` under `upload`'s own key, as a client's upload under its grant would. Unlike
    /// a store, it does not check them against the grant.
    pub fn arrive(&self, repository: RepositoryId, upload: UploadId, bytes: Vec<u8>) {
        lock(&self.incoming).insert((repository, upload), bytes);
    }

    /// The uploads `repository` holds under their own keys.
    #[must_use]
    pub fn uploads(&self, repository: RepositoryId) -> Vec<UploadId> {
        lock(&self.incoming)
            .keys()
            .filter(|(of, _)| *of == repository)
            .map(|(_, upload)| *upload)
            .collect()
    }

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
    holder: Holder,
) -> Grant {
    signed(format!("{repository}/{address}"), method, headers, holder)
}

fn signed(
    path: String,
    method: GrantMethod,
    headers: Vec<(String, String)>,
    holder: Holder,
) -> Grant {
    let host = match holder {
        Holder::Client => "client",
        Holder::Job => "job",
    };
    Grant {
        url: format!("memory://{host}/{path}"),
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
        holder: Holder,
    ) -> Result<Grant, ObjectStoreError> {
        Ok(grant(
            repository,
            address,
            GrantMethod::Put,
            vec![("content-length".to_owned(), size.to_string())],
            holder,
        ))
    }

    async fn download_grant(
        &self,
        repository: RepositoryId,
        address: Address,
        holder: Holder,
    ) -> Result<Grant, ObjectStoreError> {
        Ok(grant(
            repository,
            address,
            GrantMethod::Get,
            Vec::new(),
            holder,
        ))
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

#[async_trait::async_trait]
impl IncomingUploads for MemoryObjectStore {
    async fn grant(
        &self,
        repository: RepositoryId,
        upload: UploadId,
        _address: Address,
        size: u64,
        holder: Holder,
    ) -> Result<Grant, IncomingUploadsError> {
        Ok(signed(
            format!("incoming/{repository}/{upload}"),
            GrantMethod::Put,
            vec![("content-length".to_owned(), size.to_string())],
            holder,
        ))
    }

    async fn read(
        &self,
        repository: RepositoryId,
        upload: UploadId,
    ) -> Result<Option<Vec<u8>>, IncomingUploadsError> {
        Ok(lock(&self.incoming).get(&(repository, upload)).cloned())
    }

    async fn remove(
        &self,
        repository: RepositoryId,
        uploads: &[UploadId],
    ) -> Result<(), IncomingUploadsError> {
        let mut incoming = lock(&self.incoming);
        for upload in uploads {
            incoming.remove(&(repository, *upload));
        }
        Ok(())
    }

    async fn remove_batch(&self, repository: RepositoryId) -> Result<u64, IncomingUploadsError> {
        let mut incoming = lock(&self.incoming);
        let held = incoming.len();
        incoming.retain(|(owner, _), _| *owner != repository);
        Ok(u64::try_from(held.saturating_sub(incoming.len())).unwrap_or(u64::MAX))
    }
}

/// What is where a store's mark goes.
enum Slot {
    Mark(StoreMark),
    /// Something no mark reads as, as a store written by hand might hold.
    Scribble,
}

/// The mark of a [`MemoryObjectStore`]: its version counts the writes.
#[derive(Clone)]
pub struct MemoryStoreMarker {
    objects: Arc<Mutex<BTreeMap<(RepositoryId, Address), Held>>>,
    incoming: Arc<Mutex<Uploads>>,
    mark: Arc<Mutex<Option<(Slot, u64)>>>,
}

impl MemoryStoreMarker {
    /// Puts where the mark goes something that is not one.
    pub fn scribble(&self) {
        let mut mark = lock(&self.mark);
        let version = mark.as_ref().map_or(0, |(_, version)| *version);
        *mark = Some((Slot::Scribble, version.saturating_add(1)));
    }

    /// Takes the mark away.
    pub fn erase(&self) {
        *lock(&self.mark) = None;
    }
}

#[async_trait::async_trait]
impl StoreMarker for MemoryStoreMarker {
    async fn read(&self) -> Result<Marked, OwnershipError> {
        Ok(match &*lock(&self.mark) {
            None => Marked::Absent,
            Some((Slot::Scribble, _)) => Marked::Unreadable("it is not a mark".to_owned()),
            Some((Slot::Mark(mark), version)) => {
                Marked::Present(mark.clone(), MarkVersion(version.to_string()))
            }
        })
    }

    async fn create(&self, mark: &StoreMark) -> Result<bool, OwnershipError> {
        let mut held = lock(&self.mark);
        if held.is_some() {
            return Ok(false);
        }
        *held = Some((Slot::Mark(mark.clone()), 1));
        Ok(true)
    }

    async fn replace(
        &self,
        mark: &StoreMark,
        version: &MarkVersion,
    ) -> Result<bool, OwnershipError> {
        let mut held = lock(&self.mark);
        match &*held {
            Some((_, current)) if current.to_string() == version.0 => {
                *held = Some((Slot::Mark(mark.clone()), current.saturating_add(1)));
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn holds_objects(&self) -> Result<bool, OwnershipError> {
        Ok(!lock(&self.objects).is_empty() || !lock(&self.incoming).is_empty())
    }
}
