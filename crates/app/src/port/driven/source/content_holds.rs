//! Who holds what (ADR 0113): a row for each upload granted, and a hold for each content a holder
//! uploaded and the server accepted. These rows are the database's alone; the stored object carries
//! nothing of them, and another holder's upload of the same bytes changes nothing of the first's.

use std::collections::BTreeSet;
use std::fmt;

use crate::domain::source::address::Address;
use crate::domain::source::upload::{HeldBy, UploadId};
use crate::domain::tenancy::repository::RepositoryId;

/// One upload granted to a holder: content of `size` bytes whose SHA-256 is `address`'s, to go to
/// the key of `upload` until `expires_at`, the grant's own expiry, in seconds since
/// 1970-01-01T00:00:00Z.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct UploadGrant {
    /// The upload's own id.
    pub upload: UploadId,
    /// Who it was granted to.
    pub held_by: HeldBy,
    /// The content's address.
    pub address: Address,
    /// The content's size in bytes.
    pub size: u64,
    /// When the grant's URL stops working.
    pub expires_at: i64,
}

/// An upload as its holder accepts it: the content it was granted for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GrantedUpload {
    /// The upload's own id.
    pub upload: UploadId,
    /// The content's address.
    pub address: Address,
    /// The content's size in bytes.
    pub size: u64,
}

/// The grants and holds of every repository.
#[async_trait::async_trait]
pub trait ContentHolds: Send + Sync {
    /// Writes a row for each of `grants`.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the rows could not be written; then none is.
    async fn grant(
        &self,
        repository: RepositoryId,
        grants: &[UploadGrant],
    ) -> Result<(), ContentHoldsError>;

    /// Those of `uploads` that were granted to `held_by` in `repository`; another's, or one no
    /// row names, is left out alike.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the rows could not be read.
    async fn granted(
        &self,
        repository: RepositoryId,
        held_by: &HeldBy,
        uploads: &[UploadId],
    ) -> Result<Vec<GrantedUpload>, ContentHoldsError>;

    /// Writes that `held_by` holds each of `addresses`, accepted at `now`, in seconds since
    /// 1970-01-01T00:00:00Z; a hold already there takes the later time.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the holds could not be written; then none is.
    async fn hold(
        &self,
        repository: RepositoryId,
        held_by: &HeldBy,
        addresses: &[Address],
        now: i64,
    ) -> Result<(), ContentHoldsError>;

    /// Those of `addresses` that `held_by` holds in `repository`.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the holds could not be read.
    async fn held(
        &self,
        repository: RepositoryId,
        held_by: &HeldBy,
        addresses: &[Address],
    ) -> Result<BTreeSet<Address>, ContentHoldsError>;

    /// Every content any holder holds in `repository`, which a collection sweep keeps (ADR 0113).
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the holds could not be read.
    async fn holds(&self, repository: RepositoryId) -> Result<Vec<Address>, ContentHoldsError>;

    /// Up to `limit` grants of any repository whose URL expired before `before`, in seconds since
    /// 1970-01-01T00:00:00Z.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the rows could not be read.
    async fn abandoned(
        &self,
        before: i64,
        limit: usize,
    ) -> Result<Vec<(RepositoryId, UploadId)>, ContentHoldsError>;

    /// Removes the rows of `uploads`; one no row names is passed over.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the rows could not be removed.
    async fn forget(
        &self,
        repository: RepositoryId,
        uploads: &[UploadId],
    ) -> Result<(), ContentHoldsError>;

    /// Every holder, of any repository, with a hold accepted before `before`.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the holds could not be read.
    async fn holders(&self, before: i64) -> Result<Vec<(RepositoryId, HeldBy)>, ContentHoldsError>;

    /// Removes the holds of `held_by` in `repository` accepted before `before`, and returns how
    /// many.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the holds could not be removed.
    async fn release(
        &self,
        repository: RepositoryId,
        held_by: &HeldBy,
        before: i64,
    ) -> Result<u64, ContentHoldsError>;
}

/// Why the grants and holds did not answer; carries a description.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ContentHoldsError(pub String);

impl fmt::Display for ContentHoldsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the content holds failed: {}", self.0)
    }
}

impl std::error::Error for ContentHoldsError {}
