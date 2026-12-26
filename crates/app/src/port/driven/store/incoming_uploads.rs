//! The object store's `incoming/` namespace (ADR 0113): each upload goes to a key of its own,
//! `incoming/<repository id>/<upload id>`, which the server reads when it accepts the upload, and
//! not to the content's own key.

use std::fmt;

use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::upload::UploadId;
use crate::port::driven::store::object_store::{Grant, Holder};

/// Holds each repository's uploads until they are accepted, each under its upload's id.
#[async_trait::async_trait]
pub trait IncomingUploads: Send + Sync {
    /// A grant to upload, to `upload`'s own key, `size` bytes whose SHA-256 is `address`'s, for
    /// `holder` to send. The store takes only bytes of that size and SHA-256.
    ///
    /// # Errors
    ///
    /// The store's [`IncomingUploadsError`].
    async fn grant(
        &self,
        repository: RepositoryId,
        upload: UploadId,
        address: Address,
        size: u64,
        holder: Holder,
    ) -> Result<Grant, IncomingUploadsError>;

    /// The bytes uploaded to `upload`'s key, or `None` where nothing was.
    ///
    /// # Errors
    ///
    /// The store's [`IncomingUploadsError`].
    async fn read(
        &self,
        repository: RepositoryId,
        upload: UploadId,
    ) -> Result<Option<Vec<u8>>, IncomingUploadsError>;

    /// Removes what was uploaded to the keys of `uploads`; a key that holds nothing is passed
    /// over.
    ///
    /// # Errors
    ///
    /// The store's [`IncomingUploadsError`].
    async fn remove(
        &self,
        repository: RepositoryId,
        uploads: &[UploadId],
    ) -> Result<(), IncomingUploadsError>;

    /// Removes a bounded number of the repository's uploads, whatever their keys, for its purge,
    /// and returns how many; 0 once none is left.
    ///
    /// # Errors
    ///
    /// The store's [`IncomingUploadsError`].
    async fn remove_batch(&self, repository: RepositoryId) -> Result<u64, IncomingUploadsError>;
}

/// Why the store's `incoming/` namespace did not answer; carries a description.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct IncomingUploadsError(pub String);

impl fmt::Display for IncomingUploadsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the store's uploads failed: {}", self.0)
    }
}

impl std::error::Error for IncomingUploadsError {}
