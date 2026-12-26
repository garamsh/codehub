//! Uploads (ADR 0113): a grant to send content's bytes straight to the store, to a key of the
//! upload's own under `incoming/`; the acceptance that reads them, puts them at the content's own
//! key and writes that their holder holds them; and the sweep that removes what was abandoned.
//!
//! An upload is taken in the same way whether or not the content is stored already: the grant does
//! not look at the store, and an acceptance reads the upload, puts its bytes and removes the upload
//! either way. Another holder's upload of the same bytes is apart from the first's, and changes
//! nothing for it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use crate::domain::checks::job::JobId;
use crate::domain::source::address::Address;
use crate::domain::source::upload::{HeldBy, UploadId};
use crate::domain::tenancy::repository::RepositoryId;
use crate::port::driven::checks::job_queue::JobQueue;
use crate::port::driven::source::collection_marks::CollectionMarks;
use crate::port::driven::source::content_holds::{ContentHolds, ContentHoldsError, UploadGrant};
use crate::port::driven::source::draft_store::{DraftStore, DraftStoreError};
use crate::port::driven::source::incoming_uploads::{IncomingUploads, IncomingUploadsError};
use crate::port::driven::source::object_store::{Grant, Holder, ObjectStore, ObjectStoreError};
use crate::port::driving::source::source_control::UploadError;
use crate::use_case::environment::BackgroundEnvironment;
use crate::use_case::source::stored_file::keep;

/// How long after its URL expires an upload never accepted is removed, with its row.
pub const ABANDONED_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a hold outlives its holder: a draft's may be taken before the draft is opened.
pub const HOLD_OUTLIVES: Duration = Duration::from_secs(24 * 60 * 60);
/// The most uploads one acceptance takes.
pub const ACCEPT_LIMIT: usize = 1000;
/// The most bytes, in all, one acceptance takes.
pub const ACCEPT_BYTES: u64 = 256 * 1024 * 1024;
/// How long [`UploadSweep::run`] waits between sweeps.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// How many abandoned uploads one step removes.
const PAGE: usize = 1000;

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

/// The ports uploads are granted and accepted through.
#[derive(Clone)]
pub struct UploadPorts {
    /// The store's `incoming/` namespace.
    pub incoming: Arc<dyn IncomingUploads>,
    /// The content's own keys.
    pub objects: Arc<dyn ObjectStore>,
    /// The collection marks, which an acceptance removes before it puts.
    pub marks: Arc<dyn CollectionMarks>,
    /// The grants and the holds.
    pub holds: Arc<dyn ContentHolds>,
}

/// What a holder is told of one content it asked to upload.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum UploadAnswer {
    /// The holder holds it already, so it is not uploaded again.
    Held(Address),
    /// Upload it under this grant, then ask for its acceptance by `upload`.
    Granted {
        /// The content.
        address: Address,
        /// The upload's own id.
        upload: UploadId,
        /// Where and how to send the bytes.
        grant: Grant,
    },
}

/// How one upload was answered by its acceptance.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Acceptance {
    /// The holder holds the content now.
    Accepted(Address),
    /// The upload was not granted to the holder, or no bytes that match its grant arrived. A grant
    /// another holder was given, and one that never was, are answered alike.
    Missing,
}

/// Why uploads were not granted or accepted.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum UploadsError {
    /// A content is larger than the maximum the server accepts.
    TooLarge {
        /// The content's size, in bytes.
        size: u64,
        /// The largest size accepted, in bytes.
        max_size: u64,
    },
    /// One acceptance names more uploads than [`ACCEPT_LIMIT`]; carries how many.
    TooMany(usize),
    /// One acceptance names more bytes in all than [`ACCEPT_BYTES`]; carries how many.
    TooManyBytes(u64),
    /// A sweep is removing the content from the store: try again once it has.
    Busy(Address),
    /// No random bytes were to be had for an upload's id.
    Entropy,
    /// The grants or holds failed.
    Holds(ContentHoldsError),
    /// The store's `incoming/` namespace failed.
    Incoming(IncomingUploadsError),
    /// The object store or the marks failed.
    Objects(ObjectStoreError),
}

impl fmt::Display for UploadsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { size, max_size } => {
                write!(f, "{size} bytes exceed the {max_size} byte maximum")
            }
            Self::TooMany(count) => write!(
                f,
                "{count} uploads exceed the {ACCEPT_LIMIT} one acceptance takes"
            ),
            Self::TooManyBytes(bytes) => write!(
                f,
                "{bytes} bytes exceed the {ACCEPT_BYTES} one acceptance takes"
            ),
            Self::Busy(address) => write!(f, "object {address} is being collected; try again"),
            Self::Entropy => f.write_str("no random bytes were to be had for an upload's id"),
            Self::Holds(error) => write!(f, "{error}"),
            Self::Incoming(error) => write!(f, "{error}"),
            Self::Objects(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for UploadsError {}

impl From<ContentHoldsError> for UploadsError {
    fn from(error: ContentHoldsError) -> Self {
        Self::Holds(error)
    }
}

impl From<IncomingUploadsError> for UploadsError {
    fn from(error: IncomingUploadsError) -> Self {
        Self::Incoming(error)
    }
}

impl From<ObjectStoreError> for UploadsError {
    fn from(error: ObjectStoreError) -> Self {
        Self::Objects(error)
    }
}

/// A new upload's id, drawn at random.
fn new_upload() -> Result<UploadId, UploadsError> {
    let mut bytes = [0_u8; 16];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| UploadsError::Entropy)?;
    Ok(UploadId::from_bytes(bytes))
}

/// What `held_by` is told of each of `contents`, by address and size, in their order and once
/// each: what it holds already is not granted again, and every other is granted an upload of its
/// own, for `holder` to send, whether or not the store holds the content. The rows of the grants
/// are written before any grant is answered.
///
/// # Errors
///
/// [`UploadsError::TooLarge`] where a size exceeds `max_size`, and otherwise the failure of a port;
/// then no grant is answered.
pub async fn grant_uploads(
    ports: &UploadPorts,
    repository: RepositoryId,
    held_by: &HeldBy,
    holder: Holder,
    contents: &[(Address, u64)],
    max_size: u64,
) -> Result<Vec<UploadAnswer>, UploadsError> {
    if let Some((_, size)) = contents.iter().find(|(_, size)| *size > max_size) {
        return Err(UploadsError::TooLarge {
            size: *size,
            max_size,
        });
    }
    let addresses: Vec<Address> = contents.iter().map(|(address, _)| *address).collect();
    let held = ports.holds.held(repository, held_by, &addresses).await?;
    let mut answers = Vec::new();
    let mut rows = Vec::new();
    let mut answered = BTreeSet::new();
    for (address, size) in contents {
        if !answered.insert(*address) {
            continue;
        }
        if held.contains(address) {
            answers.push(UploadAnswer::Held(*address));
            continue;
        }
        let upload = new_upload()?;
        let grant = ports
            .incoming
            .grant(repository, upload, *address, *size, holder)
            .await?;
        rows.push(UploadGrant {
            upload,
            held_by: held_by.clone(),
            address: *address,
            size: *size,
            expires_at: grant.expires_at,
        });
        answers.push(UploadAnswer::Granted {
            address: *address,
            upload,
            grant,
        });
    }
    if !rows.is_empty() {
        ports.holds.grant(repository, &rows).await?;
    }
    Ok(answers)
}

/// Accepts each of `uploads` for `held_by` at `now`, in seconds since 1970-01-01T00:00:00Z, and
/// answers each in order. An upload granted to `held_by` whose bytes arrived and match its grant
/// is read, its content kept from collection, put at the content's own key, and held; the upload
/// is then removed. That is the same for content the store held already. An upload whose bytes
/// are gone is accepted where `held_by` holds its content, as after an acceptance asked for twice.
///
/// # Errors
///
/// [`UploadsError::TooMany`] and [`UploadsError::TooManyBytes`] past the limits of one acceptance;
/// [`UploadsError::Busy`] where a sweep is removing the content, and otherwise the failure of a
/// port. Then nothing is held; an upload not yet removed can be accepted again.
pub async fn accept(
    ports: &UploadPorts,
    repository: RepositoryId,
    held_by: &HeldBy,
    uploads: &[UploadId],
    now: i64,
) -> Result<Vec<(UploadId, Acceptance)>, UploadsError> {
    if uploads.len() > ACCEPT_LIMIT {
        return Err(UploadsError::TooMany(uploads.len()));
    }
    let granted: BTreeMap<UploadId, _> = ports
        .holds
        .granted(repository, held_by, uploads)
        .await?
        .into_iter()
        .map(|granted| (granted.upload, granted))
        .collect();
    let bytes = granted
        .values()
        .fold(0_u64, |total, granted| total.saturating_add(granted.size));
    if bytes > ACCEPT_BYTES {
        return Err(UploadsError::TooManyBytes(bytes));
    }
    let mut put = BTreeMap::new();
    let mut gone = BTreeMap::new();
    for (upload, granted) in &granted {
        match ports.incoming.read(repository, *upload).await? {
            Some(bytes)
                if u64::try_from(bytes.len()).ok() == Some(granted.size)
                    && Address::of(&bytes) == granted.address =>
            {
                // Kept before the put, so that a sweep either loses the mark or has made the
                // content missing already (ADR 0113).
                if keep(&*ports.marks, repository, &[granted.address])
                    .await?
                    .is_some()
                {
                    return Err(UploadsError::Busy(granted.address));
                }
                ports.objects.put(repository, bytes).await?;
                put.insert(*upload, granted.address);
            }
            Some(_) => {}
            None => {
                gone.insert(*upload, granted.address);
            }
        }
    }
    if !put.is_empty() {
        let accepted: Vec<Address> = put.values().copied().collect();
        ports
            .holds
            .hold(repository, held_by, &accepted, now)
            .await?;
        let removed: Vec<UploadId> = put.keys().copied().collect();
        ports.incoming.remove(repository, &removed).await?;
    }
    let held = if gone.is_empty() {
        BTreeSet::new()
    } else {
        let addresses: Vec<Address> = gone.values().copied().collect();
        ports.holds.held(repository, held_by, &addresses).await?
    };
    Ok(uploads
        .iter()
        .map(|upload| {
            let accepted = put
                .get(upload)
                .or_else(|| gone.get(upload).filter(|address| held.contains(*address)));
            let acceptance = accepted.map_or(Acceptance::Missing, |address| {
                Acceptance::Accepted(*address)
            });
            (*upload, acceptance)
        })
        .collect())
}

/// The ports [`UploadSweep`] reads and removes through.
#[derive(Clone)]
pub struct SweepPorts {
    /// The store's `incoming/` namespace.
    pub incoming: Arc<dyn IncomingUploads>,
    /// The grants and the holds.
    pub holds: Arc<dyn ContentHolds>,
    /// The drafts, which say whether a draft's holds still have their holder.
    pub drafts: Arc<dyn DraftStore>,
    /// The jobs, which say whether a job's holds still have their holder.
    pub queue: Arc<dyn JobQueue>,
}

/// The `worker`'s sweep of uploads: removes each upload not accepted, there or not, with its row,
/// [`ABANDONED_AFTER`] its URL expired, and each hold [`HOLD_OUTLIVES`] its holder: a draft not
/// open, or a job no claim holds. It removes only what this database gave out, so it does not wait
/// for collection to be turned on.
pub struct UploadSweep<E> {
    /// What it reads and removes.
    pub ports: SweepPorts,
    /// The time, a way to wait, and the log.
    pub environment: Arc<E>,
}

impl<E> UploadSweep<E>
where
    E: BackgroundEnvironment + Send + Sync,
{
    /// Sweeps every [`SWEEP_INTERVAL`] until the future is dropped.
    pub async fn run(&self) {
        loop {
            self.sweep().await;
            self.environment.sleep(SWEEP_INTERVAL).await;
        }
    }

    /// One sweep. A failure is logged, and what it concerns is left for a later sweep.
    pub async fn sweep(&self) {
        let now = self.environment.now();
        if let Err(error) = self.abandoned(now).await {
            self.environment
                .log(&format!("abandoned uploads were not removed: {error}"));
        }
        if let Err(error) = self.released(now).await {
            self.environment
                .log(&format!("holds without a holder were not removed: {error}"));
        }
    }

    /// Removes the uploads abandoned at `now`: the key first, so that a removal cut short leaves
    /// a row that finds the key again.
    async fn abandoned(&self, now: i64) -> Result<(), UploadsError> {
        let before = now.saturating_sub(seconds(ABANDONED_AFTER));
        loop {
            let page = self.ports.holds.abandoned(before, PAGE).await?;
            let mut by_repository: BTreeMap<RepositoryId, Vec<UploadId>> = BTreeMap::new();
            for (repository, upload) in &page {
                by_repository.entry(*repository).or_default().push(*upload);
            }
            for (repository, uploads) in by_repository {
                self.ports.incoming.remove(repository, &uploads).await?;
                self.ports.holds.forget(repository, &uploads).await?;
            }
            if page.len() < PAGE {
                return Ok(());
            }
        }
    }

    /// Removes, at `now`, the holds older than [`HOLD_OUTLIVES`] whose holder has ended.
    async fn released(&self, now: i64) -> Result<(), UploadsError> {
        let before = now.saturating_sub(seconds(HOLD_OUTLIVES));
        for (repository, held_by) in self.ports.holds.holders(before).await? {
            match self.ended(repository, &held_by, now).await {
                Ok(true) => {
                    self.ports
                        .holds
                        .release(repository, &held_by, before)
                        .await?;
                }
                Ok(false) => {}
                Err(error) => self.environment.log(&format!(
                    "repository {repository}: the holds of {held_by} were not removed: {error}"
                )),
            }
        }
        Ok(())
    }

    /// Whether `held_by` has ended at `now`: a draft that is not open, or a job no claim holds.
    async fn ended(
        &self,
        repository: RepositoryId,
        held_by: &HeldBy,
        now: i64,
    ) -> Result<bool, String> {
        match held_by {
            HeldBy::Draft(draft) => match self.ports.drafts.get(repository, draft).await {
                Ok(_) => Ok(false),
                Err(DraftStoreError::NotFound(_)) => Ok(true),
                Err(error) => Err(error.to_string()),
            },
            HeldBy::Job(job) => self.unclaimed(*job, now).await,
        }
    }

    async fn unclaimed(&self, job: JobId, now: i64) -> Result<bool, String> {
        self.ports
            .queue
            .token_claim(job, now)
            .await
            .map(|claim| claim.is_none())
            .map_err(|error| error.to_string())
    }
}

fn seconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}
