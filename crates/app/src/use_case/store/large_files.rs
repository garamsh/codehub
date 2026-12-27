//! Files above 8 MiB (ADR 0113 "Large files"): a holder uploads the chunks and registers their
//! list, and the `worker` reads them in order, checks each one's size, puts it at its own key and
//! computes the whole file's SHA-256. The holder asks until the file is named, and only then may it
//! record it. A `worker` that stops is replaced, once its claim ends, by one that starts over.
//!
//! As with an acceptance, the `worker` reads and puts what the holder uploaded whether or not the
//! store holds it already, and finds no chunk by another holder's upload.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use chunking::ChunkList;
use sha2::{Digest, Sha256};

use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::upload::{HeldBy, RegisteredFileId, UploadId};
use crate::port::driven::store::content_holds::{
    ClaimedRegistration, Registered, Registration, UploadGrant,
};
use crate::port::driven::store::object_store::ObjectStoreError;
use crate::port::driving::store::upload::{
    ACCEPT_BYTES, ACCEPT_LIMIT, Acceptance, Registering, UploadsError,
};
use crate::use_case::environment::BackgroundEnvironment;
use crate::use_case::store::stored_file::keep;
use crate::use_case::store::upload::{UploadPorts, accept};

/// How long a `worker`'s claim of a registration lasts; another takes it over once it has ended.
pub const CLAIM: Duration = Duration::from_secs(60);
/// How often a `worker` naming a file renews its claim, well within [`CLAIM`].
pub const RENEW_EVERY: Duration = Duration::from_secs(20);
/// How long a registration waits before it is named again, where a chunk was uploaded under a
/// grant that still stands and has not arrived, or a sweep is removing a chunk.
pub const RETRY_AFTER: Duration = Duration::from_secs(30);
/// How long [`LargeFileNaming::run`] waits where no registration is pending.
pub const IDLE_WAIT: Duration = Duration::from_secs(5);

/// Registers, for `held_by` at `now`, in seconds since 1970-01-01T00:00:00Z, the file `file`, and
/// answers its id and where it stands. Each chunk must be held by `held_by`, `readable` to it (what
/// a path of its draft holds where it may read it, or what its job was sent), or uploaded by it
/// under a grant that still stands; those held or readable take their hold anew, and those
/// uploaded are kept from the sweep of uploads while the registration is pending, so that both are
/// there when the `worker` reads them. Where any chunk is none of these, the registration is
/// missing them, and is pending again once it is registered with none missing; those uploaded
/// whose bytes arrived are then accepted as the holder's, as many as one acceptance takes, so that
/// a file whose chunks take longer to upload than a grant stands is still named (ADR 0126). A
/// stated size that is not what the chunks add up to is refused.
///
/// # Errors
///
/// [`UploadsError::TooLarge`] where the file exceeds `max_file_size`, and otherwise the failure of
/// a port.
pub async fn register(
    ports: &UploadPorts,
    repository: RepositoryId,
    held_by: &HeldBy,
    readable: &BTreeSet<Address>,
    file: Registering,
    max_file_size: u64,
    now: i64,
) -> Result<(RegisteredFileId, Registered), UploadsError> {
    let Registering { list, size } = file;
    if list.size() > max_file_size {
        return Err(UploadsError::TooLarge {
            size: list.size(),
            max_size: max_file_size,
        });
    }
    let chunks = addresses(&list);
    let unread: Vec<Address> = chunks
        .iter()
        .filter(|chunk| !readable.contains(chunk))
        .copied()
        .collect();
    let held = ports.holds.held(repository, held_by, &unread).await?;
    let unheld: Vec<Address> = unread
        .iter()
        .filter(|chunk| !held.contains(chunk))
        .copied()
        .collect();
    let mut standing: Vec<UploadGrant> = ports
        .holds
        .uploads_of(repository, held_by, &unheld)
        .await?
        .into_iter()
        .filter(|grant| grant.expires_at > now)
        .collect();
    let uploaded: BTreeSet<Address> = standing.iter().map(|grant| grant.address).collect();
    let missing: Vec<Address> = unheld
        .into_iter()
        .filter(|chunk| !uploaded.contains(chunk))
        .collect();
    let found = if size != list.size() {
        Registered::Refused(format!(
            "the file is stated as {size} bytes and its chunks add up to {}",
            list.size()
        ))
    } else if missing.is_empty() {
        Registered::Pending
    } else {
        Registered::Missing(missing)
    };
    if matches!(found, Registered::Missing(_)) {
        let accepted = accept_arrived(ports, repository, held_by, &standing, now).await?;
        standing.retain(|grant| !accepted.contains(&grant.upload));
    }
    if found == Registered::Pending {
        let kept: Vec<Address> = chunks
            .iter()
            .filter(|chunk| !uploaded.contains(chunk))
            .copied()
            .collect();
        if !kept.is_empty() {
            ports.holds.hold(repository, held_by, &kept, now).await?;
        }
    }
    let uploads: Vec<UploadId> = standing.iter().map(|grant| grant.upload).collect();
    let registration = Registration {
        id: new_registration()?,
        held_by: held_by.clone(),
        list,
    };
    Ok(ports
        .holds
        .register(repository, &registration, size, &found, &uploads, now)
        .await?)
}

/// Accepts for `held_by` at `now` those of `standing` whose bytes arrived, taking them in order up
/// to what one acceptance takes ([`ACCEPT_LIMIT`], [`ACCEPT_BYTES`]), and answers the uploads it
/// accepted. Where a sweep is removing one's content, it answers none, and they stay uploaded for
/// the next registration.
async fn accept_arrived(
    ports: &UploadPorts,
    repository: RepositoryId,
    held_by: &HeldBy,
    standing: &[UploadGrant],
    now: i64,
) -> Result<BTreeSet<UploadId>, UploadsError> {
    let mut bytes = 0_u64;
    let mut uploads = Vec::new();
    for grant in standing.iter().take(ACCEPT_LIMIT) {
        bytes = bytes.saturating_add(grant.size);
        if bytes > ACCEPT_BYTES {
            break;
        }
        uploads.push(grant.upload);
    }
    if uploads.is_empty() {
        return Ok(BTreeSet::new());
    }
    match accept(ports, repository, held_by, &uploads, now).await {
        Ok(answers) => Ok(answers
            .into_iter()
            .filter(|(_, acceptance)| matches!(acceptance, Acceptance::Accepted(_)))
            .map(|(upload, _)| upload)
            .collect()),
        Err(UploadsError::Busy(_)) => Ok(BTreeSet::new()),
        Err(error) => Err(error),
    }
}

/// Where the registration `id` of `held_by` stands; `None` where `held_by` registered none of
/// that id, whether or not another did.
///
/// # Errors
///
/// The failure of a port.
pub async fn registered(
    ports: &UploadPorts,
    repository: RepositoryId,
    held_by: impl Fn(&HeldBy) -> bool,
    id: RegisteredFileId,
) -> Result<Option<Registered>, UploadsError> {
    Ok(ports
        .holds
        .registration(repository, id)
        .await?
        .filter(|(registrant, _)| held_by(registrant))
        .map(|(_, registered)| registered))
}

/// A new registration's id, drawn at random.
fn new_registration() -> Result<RegisteredFileId, UploadsError> {
    let mut bytes = [0_u8; 16];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| UploadsError::Entropy)?;
    Ok(RegisteredFileId::from_bytes(bytes))
}

/// The chunks `list` names, once each, in the order they first appear.
fn addresses(list: &ChunkList) -> Vec<Address> {
    let mut seen = BTreeSet::new();
    list.chunks()
        .iter()
        .map(|chunk| Address::from_digest(chunk.digest))
        .filter(|address| seen.insert(*address))
        .collect()
}

/// How one claim of a registration ended.
enum Naming {
    /// Every chunk was read: the whole file's SHA-256.
    Named([u8; 32]),
    /// These chunks are neither held nor uploaded.
    Missing(Vec<Address>),
    /// The chunks are not what the list says: why.
    Refused(String),
    /// A chunk has not arrived under a grant that still stands, or a sweep is removing one: name
    /// the file again after [`RETRY_AFTER`].
    Later,
    /// Another `worker` took the registration over.
    Lost,
}

/// The `worker`'s naming of registered files, one at a time.
pub struct LargeFileNaming<E> {
    /// What it reads and puts through.
    pub ports: UploadPorts,
    /// The time, a way to wait, and the log.
    pub environment: Arc<E>,
}

impl<E> LargeFileNaming<E>
where
    E: BackgroundEnvironment + Send + Sync,
{
    /// Names registered files until the future is dropped, waiting [`IDLE_WAIT`] where none is
    /// pending or a step failed.
    pub async fn run(&self) {
        loop {
            match self.step().await {
                Ok(true) => {}
                Ok(false) => self.environment.sleep(IDLE_WAIT).await,
                Err(error) => {
                    self.environment
                        .log(&format!("a large file was not named: {error}"));
                    self.environment.sleep(IDLE_WAIT).await;
                }
            }
        }
    }

    /// Claims one pending registration that no claim holds and names it, and answers whether there
    /// was one.
    ///
    /// # Errors
    ///
    /// The failure of a port. Then the claim is left to end, and another `worker` starts over.
    pub async fn step(&self) -> Result<bool, UploadsError> {
        let now = self.environment.now();
        let Some(claimed) = self
            .ports
            .holds
            .claim_registration(now, now.saturating_add(seconds(CLAIM)))
            .await?
        else {
            return Ok(false);
        };
        let (outcome, until) = match self.name(&claimed).await? {
            Naming::Named(sha256) => (Registered::Named(sha256), self.environment.now()),
            Naming::Missing(missing) => (Registered::Missing(missing), self.environment.now()),
            Naming::Refused(reason) => (Registered::Refused(reason), self.environment.now()),
            Naming::Later => (
                Registered::Pending,
                self.environment.now().saturating_add(seconds(RETRY_AFTER)),
            ),
            Naming::Lost => return Ok(true),
        };
        // Kept before the file is answered as named, so a landing of it finds the value.
        if let Registered::Named(sha256) = &outcome {
            self.ports
                .holds
                .keep_file_sha256(claimed.repository, claimed.registration.address(), *sha256)
                .await?;
        }
        self.ports
            .holds
            .finish_registration(&claimed, &outcome, until)
            .await?;
        Ok(true)
    }

    /// Reads the chunks of `claimed` in order, puts each that its holder uploaded at its own key and
    /// holds it, and then the chunk list, and computes the whole file's SHA-256.
    async fn name(&self, claimed: &ClaimedRegistration) -> Result<Naming, UploadsError> {
        let repository = claimed.repository;
        let Registration { held_by, list, .. } = &claimed.registration;
        let chunks = addresses(list);
        let mut held = self.ports.holds.held(repository, held_by, &chunks).await?;
        let unheld: Vec<Address> = chunks
            .iter()
            .filter(|chunk| !held.contains(chunk))
            .copied()
            .collect();
        let mut uploads: BTreeMap<Address, Vec<UploadGrant>> = BTreeMap::new();
        for grant in self
            .ports
            .holds
            .uploads_of(repository, held_by, &unheld)
            .await?
        {
            uploads.entry(grant.address).or_default().push(grant);
        }
        let missing: Vec<Address> = unheld
            .into_iter()
            .filter(|chunk| !uploads.contains_key(chunk))
            .collect();
        if !missing.is_empty() {
            return Ok(Naming::Missing(missing));
        }
        let mut whole = Sha256::new();
        let mut renewed = self.environment.monotonic();
        for chunk in list.chunks() {
            let address = Address::from_digest(chunk.digest);
            let bytes = if held.contains(&address) {
                if keep(&*self.ports.marks, repository, &[address])
                    .await?
                    .is_some()
                {
                    return Ok(Naming::Later);
                }
                match self.ports.objects.get(repository, address).await {
                    Ok(bytes) => bytes,
                    Err(ObjectStoreError::NotFound(_)) => {
                        return Ok(Naming::Missing(vec![address]));
                    }
                    Err(error) => return Err(error.into()),
                }
            } else {
                let granted = uploads.get(&address).map_or(&[][..], Vec::as_slice);
                match self.put(repository, held_by, granted).await? {
                    Put::Done(bytes) => {
                        held.insert(address);
                        bytes
                    }
                    Put::Later => return Ok(Naming::Later),
                    Put::Missing => return Ok(Naming::Missing(vec![address])),
                }
            };
            if u64::try_from(bytes.len()).ok() != Some(u64::from(chunk.length)) {
                return Ok(Naming::Refused(format!(
                    "chunk {address} is {} bytes and the list says {}",
                    bytes.len(),
                    chunk.length
                )));
            }
            if Address::of(&bytes) != address {
                return Ok(Naming::Refused(format!(
                    "the bytes stored as chunk {address} are not that chunk's"
                )));
            }
            whole.update(&bytes);
            let at = self.environment.monotonic();
            if at.saturating_sub(renewed) >= RENEW_EVERY {
                let until = self.environment.now().saturating_add(seconds(CLAIM));
                if !self.ports.holds.renew_registration(claimed, until).await? {
                    return Ok(Naming::Lost);
                }
                renewed = at;
            }
        }
        let encoded = list.encode();
        let named = Address::of(&encoded);
        if keep(&*self.ports.marks, repository, &[named])
            .await?
            .is_some()
        {
            return Ok(Naming::Later);
        }
        self.ports.objects.put(repository, encoded).await?;
        self.ports
            .holds
            .hold(repository, held_by, &[named], self.environment.now())
            .await?;
        Ok(Naming::Named(whole.finalize().into()))
    }

    /// Puts the bytes of the first of `granted`, one chunk's uploads, that arrived and match their
    /// grant, holds them for `held_by` and removes the upload.
    async fn put(
        &self,
        repository: RepositoryId,
        held_by: &HeldBy,
        granted: &[UploadGrant],
    ) -> Result<Put, UploadsError> {
        for grant in granted {
            let Some(bytes) = self.ports.incoming.read(repository, grant.upload).await? else {
                continue;
            };
            if u64::try_from(bytes.len()).ok() != Some(grant.size)
                || Address::of(&bytes) != grant.address
            {
                continue;
            }
            // Kept before the put, so that a sweep either loses the mark or has made the content
            // missing already (ADR 0113).
            if keep(&*self.ports.marks, repository, &[grant.address])
                .await?
                .is_some()
            {
                return Ok(Put::Later);
            }
            self.ports.objects.put(repository, bytes.clone()).await?;
            self.ports
                .holds
                .hold(
                    repository,
                    held_by,
                    &[grant.address],
                    self.environment.now(),
                )
                .await?;
            self.ports
                .incoming
                .remove(repository, &[grant.upload])
                .await?;
            return Ok(Put::Done(bytes));
        }
        let now = self.environment.now();
        Ok(if granted.iter().any(|grant| grant.expires_at > now) {
            Put::Later
        } else {
            Put::Missing
        })
    }
}

/// What became of a chunk's uploads.
enum Put {
    /// One was put, with these bytes.
    Done(Vec<u8>),
    /// None has arrived, and a grant still stands; or a sweep is removing the chunk.
    Later,
    /// None arrived, and no grant stands.
    Missing,
}

fn seconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}
