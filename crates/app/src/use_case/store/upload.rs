//! Uploads (ADR 0113): a grant to send content's bytes straight to the store, to a key of the
//! upload's own under `incoming/`; the acceptance that reads them, puts them at the content's own
//! key and writes that their holder holds them; and the sweep that removes what was abandoned.
//!
//! An upload is taken in the same way whether or not the content is stored already: the grant does
//! not look at the store, and an acceptance reads the upload, puts its bytes and removes the upload
//! either way. Another holder's upload of the same bytes is apart from the first's, and changes
//! nothing for it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use crate::domain::checks::job::JobId;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::upload::{HeldBy, UploadId};
use crate::port::driven::checks::job_queue::JobQueue;
use crate::port::driven::store::collection_marks::CollectionMarks;
use crate::port::driven::store::content_holds::{ContentHolds, UploadGrant};
use crate::port::driven::store::incoming_uploads::IncomingUploads;
use crate::port::driven::store::object_store::{Holder, ObjectStore};
use crate::port::driven::workspaces::draft_store::{DraftStore, DraftStoreError};
use crate::port::driving::store::upload::{
    ACCEPT_BYTES, ACCEPT_LIMIT, Acceptance, Upload, UploadAnswer, UploadsError,
};
use crate::use_case::environment::BackgroundEnvironment;
use crate::use_case::store::stored_file::keep;

/// How long after its URL expires an upload never accepted is removed, with its row.
pub const ABANDONED_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a hold outlives its holder: a draft's may be taken before the draft is opened.
pub const HOLD_OUTLIVES: Duration = Duration::from_secs(24 * 60 * 60);
/// How long [`UploadSweep::run`] waits between sweeps.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// How many abandoned uploads one step removes.
const PAGE: usize = 1000;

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

/// A new upload's id, drawn at random.
fn new_upload() -> Result<UploadId, UploadsError> {
    let mut bytes = [0_u8; 16];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| UploadsError::Entropy)?;
    Ok(UploadId::from_bytes(bytes))
}

/// How many uploads an acceptance puts at most before it writes their holds and removes them, so
/// that one cut short keeps what it accepted: asking again answers that accepted, and reads none of
/// it.
const ACCEPT_STEP: usize = 100;

/// How many bytes an acceptance puts at most before it writes their holds, as [`ACCEPT_STEP`] says
/// of uploads.
const ACCEPT_STEP_BYTES: u64 = 32 * 1024 * 1024;

/// What `held_by` is told of each of `contents`, by address and size, in their order and once
/// each, at `now`, in seconds since 1970-01-01T00:00:00Z: what it holds already, or may read
/// without holding (`readable`), is not granted again, and its hold is taken at `now`, so that the
/// sweep leaves it until `held_by` records it, and it stays nameable once it is no longer
/// readable; every other is granted an upload of its own, for `holder` to send, whether or not the
/// store holds the content. The rows of the grants are written before any grant is answered.
///
/// # Errors
///
/// [`UploadsError::TooMany`] past [`ACCEPT_LIMIT`] contents, [`UploadsError::TooLarge`] where a
/// size exceeds `max_size` or what one acceptance takes ([`ACCEPT_BYTES`]), and otherwise the
/// failure of a port; then no grant is answered.
#[expect(
    clippy::too_many_arguments,
    reason = "each is a separate fact of the request, and its two callers pass each once"
)]
pub async fn grant_uploads(
    ports: &UploadPorts,
    repository: RepositoryId,
    held_by: &HeldBy,
    readable: &BTreeSet<Address>,
    holder: Holder,
    contents: &[Upload],
    max_size: u64,
    now: i64,
) -> Result<Vec<UploadAnswer>, UploadsError> {
    if contents.len() > ACCEPT_LIMIT {
        return Err(UploadsError::TooMany(contents.len()));
    }
    let max_size = max_size.min(ACCEPT_BYTES);
    if let Some(upload) = contents.iter().find(|upload| upload.size > max_size) {
        return Err(UploadsError::TooLarge {
            size: upload.size,
            max_size,
        });
    }
    let (read, unread): (Vec<Address>, Vec<Address>) = contents
        .iter()
        .map(|upload| upload.address)
        .partition(|address| readable.contains(address));
    let mut held = ports.holds.held(repository, held_by, &unread).await?;
    held.extend(read);
    let mut answers = Vec::new();
    let mut rows = Vec::new();
    let mut answered = BTreeSet::new();
    for content in contents {
        let address = content.address;
        if !answered.insert(address) {
            continue;
        }
        if held.contains(&address) {
            answers.push(UploadAnswer::Held(address));
            continue;
        }
        let upload = new_upload()?;
        let grant = ports
            .incoming
            .grant(repository, upload, address, content.size, holder)
            .await?;
        rows.push(UploadGrant {
            upload,
            held_by: held_by.clone(),
            address,
            size: content.size,
            expires_at: grant.expires_at,
        });
        answers.push(UploadAnswer::Granted {
            address,
            upload,
            grant,
        });
    }
    if !held.is_empty() {
        let renewed: Vec<Address> = held.into_iter().collect();
        ports.holds.hold(repository, held_by, &renewed, now).await?;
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
/// The holds are written [`ACCEPT_STEP`] uploads or [`ACCEPT_STEP_BYTES`] at a time.
///
/// # Errors
///
/// [`UploadsError::TooMany`] and [`UploadsError::TooManyBytes`] past the limits of one acceptance;
/// [`UploadsError::Busy`] where a sweep is removing the content, and otherwise the failure of a
/// port. Then what was held before stays held, and an upload not yet removed can be accepted
/// again.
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
    let mut step = Vec::new();
    let mut step_bytes = 0_u64;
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
                step.push((*upload, granted.address));
                step_bytes = step_bytes.saturating_add(granted.size);
                if step.len() == ACCEPT_STEP || step_bytes >= ACCEPT_STEP_BYTES {
                    hold_step(ports, repository, held_by, &step, now).await?;
                    step.clear();
                    step_bytes = 0;
                }
            }
            Some(_) => {}
            None => {
                gone.insert(*upload, granted.address);
            }
        }
    }
    hold_step(ports, repository, held_by, &step, now).await?;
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

/// Writes that `held_by` holds what `step` put, then removes its uploads.
async fn hold_step(
    ports: &UploadPorts,
    repository: RepositoryId,
    held_by: &HeldBy,
    step: &[(UploadId, Address)],
    now: i64,
) -> Result<(), UploadsError> {
    if step.is_empty() {
        return Ok(());
    }
    let accepted: Vec<Address> = step.iter().map(|(_, address)| *address).collect();
    ports
        .holds
        .hold(repository, held_by, &accepted, now)
        .await?;
    let removed: Vec<UploadId> = step.iter().map(|(upload, _)| *upload).collect();
    ports.incoming.remove(repository, &removed).await?;
    Ok(())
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
