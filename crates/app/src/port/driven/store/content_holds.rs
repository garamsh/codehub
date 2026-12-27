//! Who holds what (ADR 0113): a row for each upload granted, a hold for each content a holder
//! uploaded and the server accepted, and a registration for each file above 8 MiB a holder asked
//! the `worker` to name. These rows are the database's alone; the stored object carries nothing of
//! them, and another holder's upload of the same bytes changes nothing of the first's.

use std::collections::BTreeSet;
use std::fmt;

use chunking::ChunkList;

use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::upload::{HeldBy, RegisteredFileId, UploadId};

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

/// A file above 8 MiB that a holder registered (ADR 0113 "Large files"): its chunks, in file order,
/// which the `worker` reads to name the whole file.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Registration {
    /// Its id: the one drawn for it where it is new, and else the one it was given then.
    pub id: RegisteredFileId,
    /// Who registered it, and holds it once it is named.
    pub held_by: HeldBy,
    /// Its chunks.
    pub list: ChunkList,
}

impl Registration {
    /// The address of the chunk list, which names the file in a tree.
    #[must_use]
    pub fn address(&self) -> Address {
        Address::of(&self.list.encode())
    }
}

/// Where a registration stands.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Registered {
    /// The `worker` has yet to name it, or is naming it.
    Pending,
    /// Its holder neither holds these chunks nor uploaded them under a grant that still stands.
    Missing(Vec<Address>),
    /// It cannot be named however often it is asked again: carries why, such as a chunk whose
    /// bytes are not what the list says.
    Refused(String),
    /// Named: its holder holds it, and the whole file's bytes have this SHA-256.
    Named([u8; 32]),
}

/// A registration a `worker` claimed, until its claim ends: `attempt` counts the claims of it, so
/// that a `worker` whose claim another took over writes nothing more of it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ClaimedRegistration {
    /// The repository it is in.
    pub repository: RepositoryId,
    /// What was registered.
    pub registration: Registration,
    /// Which claim of it this is.
    pub attempt: i64,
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

    /// The grants of `held_by` in `repository` of content at one of `addresses`, whichever has
    /// expired or not.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the rows could not be read.
    async fn uploads_of(
        &self,
        repository: RepositoryId,
        held_by: &HeldBy,
        addresses: &[Address],
    ) -> Result<Vec<UploadGrant>, ContentHoldsError>;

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
    /// 1970-01-01T00:00:00Z, other than those a pending registration keeps.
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

    /// Writes `registration`, stated as `size` bytes, in `repository` at `now`, in seconds since
    /// 1970-01-01T00:00:00Z, and answers its id and where it stands then. One not there is written
    /// as `found` says it stands, and so is one the `worker` found missing, one refused that was
    /// stated as another size, and one named whose chunk list its holder no longer holds; one
    /// named whose list it holds takes that hold anew at `now`, and any other stands as it was.
    /// Where it stands pending then, each of `kept`, the holder's uploads of its chunks under
    /// grants that still stand, is not swept while it is.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the rows could not be written; then none is.
    async fn register(
        &self,
        repository: RepositoryId,
        registration: &Registration,
        size: u64,
        found: &Registered,
        kept: &[UploadId],
        now: i64,
    ) -> Result<(RegisteredFileId, Registered), ContentHoldsError>;

    /// Who registered the file `id` in `repository`, and where it stands; `None` where no
    /// registration has that id.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the row could not be read.
    async fn registration(
        &self,
        repository: RepositoryId,
        id: RegisteredFileId,
    ) -> Result<Option<(HeldBy, Registered)>, ContentHoldsError>;

    /// Those of the chunk lists `lists` whose files `held_by` registered and the `worker` named.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the rows could not be read.
    async fn named(
        &self,
        repository: RepositoryId,
        held_by: &HeldBy,
        lists: &[Address],
    ) -> Result<BTreeSet<Address>, ContentHoldsError>;

    /// Keeps `sha256` as the SHA-256 of the whole file whose chunk list is `list` in
    /// `repository`, as the server read it from the chunks. The first kept stays.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the row could not be written.
    async fn keep_file_sha256(
        &self,
        repository: RepositoryId,
        list: Address,
        sha256: [u8; 32],
    ) -> Result<(), ContentHoldsError>;

    /// The SHA-256 kept of the whole file whose chunk list is `list` in `repository`; `None` where
    /// none is.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the row could not be read.
    async fn file_sha256(
        &self,
        repository: RepositoryId,
        list: Address,
    ) -> Result<Option<[u8; 32]>, ContentHoldsError>;

    /// Claims, until `until`, one pending registration of any repository that no claim holds at
    /// `now`, both in seconds since 1970-01-01T00:00:00Z; `None` where there is none. Two callers
    /// never hold one at once.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the rows could not be read or written.
    async fn claim_registration(
        &self,
        now: i64,
        until: i64,
    ) -> Result<Option<ClaimedRegistration>, ContentHoldsError>;

    /// Holds `claimed` until `until`, and answers whether it was still that claim's.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the row could not be written.
    async fn renew_registration(
        &self,
        claimed: &ClaimedRegistration,
        until: i64,
    ) -> Result<bool, ContentHoldsError>;

    /// Ends `claimed` with `outcome`, or, for [`Registered::Pending`], leaves it pending with no
    /// claim from `until` on, and answers whether it was still that claim's.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the row could not be written.
    async fn finish_registration(
        &self,
        claimed: &ClaimedRegistration,
        outcome: &Registered,
        until: i64,
    ) -> Result<bool, ContentHoldsError>;

    /// Every holder, of any repository, with a hold accepted or a file registered before
    /// `before`.
    ///
    /// # Errors
    ///
    /// [`ContentHoldsError`] where the holds could not be read.
    async fn holders(&self, before: i64) -> Result<Vec<(RepositoryId, HeldBy)>, ContentHoldsError>;

    /// Removes the holds of `held_by` in `repository` accepted before `before`, and the files it
    /// registered before then, and returns how many holds.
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
