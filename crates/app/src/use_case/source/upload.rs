//! Upload grants: permission to send an object's bytes straight to the store, up to a maximum
//! size.

use crate::domain::source::address::Address;
use crate::domain::tenancy::repository::RepositoryId;
use crate::port::driven::source::object_store::{Grant, Holder, ObjectStore};
use crate::port::driving::source::source_control::UploadError;

/// A grant for a client of the user API to upload the `size` bytes of the object `address` to
/// `repository`.
///
/// # Errors
///
/// [`UploadError::TooLarge`] where `size` exceeds `max_size`, and otherwise the failure of the
/// object store.
pub async fn request_upload(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    address: Address,
    size: u64,
    max_size: u64,
) -> Result<Grant, UploadError> {
    if size > max_size {
        return Err(UploadError::TooLarge { size, max_size });
    }
    Ok(objects
        .upload_grant(repository, address, size, Holder::Client)
        .await?)
}
