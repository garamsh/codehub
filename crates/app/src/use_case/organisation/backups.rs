//! The backup sweep: in the `worker` role, backs up each repository on its schedule and prunes its
//! layout, one repository at a time under a lease (ADR 0071, points 10 and 11).

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::domain::organisation::repository::RepositoryId;
use crate::observability::BUNDLE_BACKUPS;
use crate::port::driven::ledger::changeset_log::ChangesetLog;
use crate::port::driven::organisation::backup_schedule::{BackupClaim, BackupSchedule, Standing};
use crate::port::driven::organisation::bundle_format::BundleFormat;
use crate::port::driven::organisation::bundle_store::{BundleDestination, BundleStore};
use crate::port::driven::organisation::repository_directory::RepositoryDirectory;
use crate::port::driven::store::object_store::ObjectStore;
use crate::use_case::environment::BackgroundEnvironment;
use crate::use_case::organisation::backup_bundle::{BackedUp, Backup, BackupError};
use crate::use_case::organisation::bundle_writing::Progress;
use crate::use_case::organisation::prune_bundles::Prune;

/// How long a claim lasts; a backup renews it between its steps.
pub const LEASE: Duration = Duration::from_secs(15 * 60);
/// How often a running backup renews its claim, at most.
const RENEWAL: Duration = Duration::from_secs(5 * 60);
/// How long a layout whose backup failed waits before it is tried again, at most.
pub const RETRY: Duration = Duration::from_secs(60 * 60);
/// How long [`Backups::run`] waits where nothing is due.
pub const IDLE_WAIT: Duration = Duration::from_secs(60);

/// What a backup keeps to.
#[derive(Clone, Debug)]
pub struct BackupSettings {
    /// How long after a backup the next is due.
    pub interval: Duration,
    /// How many increments may follow a full bundle.
    pub increments: u32,
    /// How long a backup is kept; `None` prunes nothing, as an operator's backup does unless a
    /// retention is given.
    pub retention: Option<Duration>,
    /// The most a layer's entries hold before compression.
    pub layer_limit: u64,
    /// The version of codehub writing the bundles.
    pub codehub_version: String,
}

/// How one pass ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Swept {
    /// Nothing was due.
    Idle,
    /// The schedule could not be claimed from.
    Unavailable,
    /// The claimed layout was backed up, pruned or removed as its repository's standing asks.
    Done,
    /// A step failed; the layout is due again after [`RETRY`].
    Failed,
}

/// Why [`Backups::back_up`] did not back a repository up.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum BackUpError {
    /// Another backup holds the repository's layout.
    Held,
    /// The repository is hidden, deleted or gone.
    NotLive,
    /// The schedule could not be claimed from; carries a description.
    Schedule(String),
    /// The backup or the prune failed; carries a description.
    Failed(String),
}

impl fmt::Display for BackUpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Held => write!(f, "another backup of the repository is running"),
            Self::NotLive => write!(f, "the repository is hidden or deleted"),
            Self::Schedule(error) => write!(f, "{error}"),
            Self::Failed(error) => write!(f, "the backup failed: {error}"),
        }
    }
}

impl std::error::Error for BackUpError {}

/// Backs up and prunes the repositories' layouts.
pub struct Backups<E> {
    /// When each layout is due, and its claim.
    pub schedule: Arc<dyn BackupSchedule>,
    /// Where the layouts are.
    pub destination: Arc<dyn BundleDestination>,
    /// Where the repositories' names are looked up.
    pub directory: Arc<dyn RepositoryDirectory>,
    /// Where their changesets and refs are read.
    pub log: Arc<dyn ChangesetLog>,
    /// Where their objects are read.
    pub objects: Arc<dyn ObjectStore>,
    /// How a layout is written.
    pub format: Arc<dyn BundleFormat>,
    /// What a backup keeps to.
    pub settings: BackupSettings,
    /// The time, a way to wait, and the log.
    pub environment: Arc<E>,
}

pub(crate) fn seconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

/// Renews a claim between a sweep's steps, and stops the sweep once the claim is lost.
pub(crate) struct Renewal<'a, E> {
    schedule: &'a dyn BackupSchedule,
    claim: BackupClaim,
    environment: &'a E,
    renewed: Mutex<Duration>,
}

impl<'a, E> Renewal<'a, E>
where
    E: BackgroundEnvironment,
{
    /// The renewal of `claim`, just taken from `schedule`.
    pub(crate) fn new(
        schedule: &'a dyn BackupSchedule,
        claim: BackupClaim,
        environment: &'a E,
    ) -> Self {
        Self {
            schedule,
            claim,
            environment,
            renewed: Mutex::new(environment.monotonic()),
        }
    }
}

#[async_trait::async_trait]
impl<E> Progress for Renewal<'_, E>
where
    E: BackgroundEnvironment + Send + Sync,
{
    async fn proceed(&self) -> bool {
        let now = self.environment.monotonic();
        let last = *self.renewed.lock().unwrap_or_else(PoisonError::into_inner);
        if now.saturating_sub(last) < RENEWAL {
            return true;
        }
        self.renew(now).await
    }

    async fn confirm(&self) -> bool {
        self.renew(self.environment.monotonic()).await
    }
}

impl<E> Renewal<'_, E>
where
    E: BackgroundEnvironment + Send + Sync,
{
    /// Renews the lease; `now` is the monotonic time it is renewed as of.
    async fn renew(&self, now: Duration) -> bool {
        let renewed = self
            .schedule
            .renew(&self.claim, self.environment.now(), seconds(LEASE))
            .await;
        match renewed {
            Ok(true) => {
                *self.renewed.lock().unwrap_or_else(PoisonError::into_inner) = now;
                true
            }
            Ok(false) => false,
            Err(error) => {
                self.environment.log(&format!("{error}"));
                false
            }
        }
    }
}

impl<E> Backups<E>
where
    E: BackgroundEnvironment + Send + Sync,
{
    /// Sweeps until the future is dropped.
    pub async fn run(&self) {
        loop {
            match self.pass().await {
                Swept::Idle | Swept::Unavailable => self.environment.sleep(IDLE_WAIT).await,
                Swept::Done | Swept::Failed => {}
            }
        }
    }

    /// Claims one due layout and backs it up, prunes it or removes it.
    pub async fn pass(&self) -> Swept {
        let now = self.environment.now();
        let claim = match self.schedule.claim(now, seconds(LEASE)).await {
            Ok(Some(claim)) => claim,
            Ok(None) => return Swept::Idle,
            Err(error) => {
                self.environment.log(&format!("{error}"));
                return Swept::Unavailable;
            }
        };
        match self.settle(&claim).await {
            Ok(_) => Swept::Done,
            Err(_) => Swept::Failed,
        }
    }

    /// Backs up `repository` now, due or not, under the same claim as the sweep's, and prunes its
    /// layout; what `codehub bundle backup` runs. `Ok(None)` where it was deleted meanwhile.
    ///
    /// # Errors
    ///
    /// [`BackUpError`] naming why.
    pub async fn back_up(&self, repository: RepositoryId) -> Result<Option<BackedUp>, BackUpError> {
        let now = self.environment.now();
        let claim = self
            .schedule
            .claim_repository(repository, now, seconds(LEASE))
            .await
            .map_err(|error| BackUpError::Schedule(error.to_string()))?
            .ok_or(BackUpError::Held)?;
        if claim.standing != Standing::Live {
            self.finish(&claim, now).await;
            return Err(BackUpError::NotLive);
        }
        self.settle(&claim).await.map_err(BackUpError::Failed)
    }

    /// Does what `claim` asks, counts it, and releases the claim with the layout's next turn.
    async fn settle(&self, claim: &BackupClaim) -> Result<Option<BackedUp>, String> {
        let store = self.destination.layout(claim.repository);
        let outcome = self.sweep(claim, store.as_ref()).await;
        let label = match &outcome {
            Ok(Some(BackedUp::Full)) => "full",
            Ok(Some(BackedUp::Increment)) => "increment",
            Ok(Some(BackedUp::Unchanged)) => "unchanged",
            Ok(None) => "pruned",
            Err(_) => "failed",
        };
        metrics::counter!(BUNDLE_BACKUPS, "outcome" => label).increment(1);
        let finished = self.environment.now();
        let next = match &outcome {
            Ok(_) => finished.saturating_add(seconds(self.settings.interval)),
            Err(error) => {
                self.environment.log(&format!(
                    "the backup of repository {} failed: {error}",
                    claim.repository.value()
                ));
                finished.saturating_add(seconds(self.settings.interval.min(RETRY)))
            }
        };
        self.finish(claim, next).await;
        outcome
    }

    async fn finish(&self, claim: &BackupClaim, next: i64) {
        if let Err(error) = self.schedule.finish(claim, next).await {
            // The claim lapses on its own, and the layout is claimed again then.
            self.environment.log(&format!("{error}"));
        }
    }

    /// Does what `claim`'s standing asks of its layout, and returns the backup where it took one.
    async fn sweep(
        &self,
        claim: &BackupClaim,
        store: &dyn BundleStore,
    ) -> Result<Option<BackedUp>, String> {
        let installation = self
            .schedule
            .installation()
            .await
            .map_err(|error| error.to_string())?;
        // One renewal for the backup and the prune: each step of either keeps the claim, and
        // neither writes or removes once it is lost.
        let renewal = Renewal::new(self.schedule.as_ref(), *claim, self.environment.as_ref());
        let backed_up = match claim.standing {
            Standing::Live => {
                let backup = Backup {
                    directory: self.directory.as_ref(),
                    log: self.log.as_ref(),
                    objects: self.objects.as_ref(),
                    store,
                    format: self.format.as_ref(),
                    layer_limit: self.settings.layer_limit,
                    increments: self.settings.increments,
                    codehub_version: &self.settings.codehub_version,
                    installation: &installation,
                    progress: &renewal,
                };
                match backup.run(claim.repository, self.environment.now()).await {
                    Ok(backed_up) => Some(backed_up),
                    // Deleted since it was claimed: it is pruned as a deleted one is.
                    Err(BackupError::Gone) => None,
                    Err(error) => return Err(error.to_string()),
                }
            }
            Standing::Deleted | Standing::Gone => None,
        };
        // Without a retention, as an operator's backup is unless one is given, nothing is pruned.
        let Some(retention) = self.settings.retention else {
            return Ok(backed_up);
        };
        let now = self.environment.now();
        let prune = Prune {
            store,
            format: self.format.as_ref(),
            installation: &installation,
            progress: &renewal,
        };
        let pruned = prune
            .run(
                now,
                now.saturating_sub(seconds(retention)),
                claim.standing != Standing::Gone,
            )
            .await
            .map_err(|error| error.to_string())?;
        if pruned.missing > 0 {
            self.environment.log(&format!(
                "backup: repository {}: {} bundles whose manifest the layout lacks left its index; \
                 they could not be restored",
                claim.repository.value(),
                pruned.missing
            ));
        }
        if pruned.unreadable > 0 {
            self.environment.log(&format!(
                "backup: repository {}: {} bundles do not decode, as a later codehub's may not; \
                 they are kept, and no blob is removed from the layout while they are there",
                claim.repository.value(),
                pruned.unreadable
            ));
        }
        if pruned.none_importable {
            self.environment.log(&format!(
                "backup: repository {}: no bundle in the layout imports; nothing was pruned from it",
                claim.repository.value()
            ));
        }
        if claim.standing == Standing::Gone && pruned.left == 0 && pruned.held == 0 {
            self.schedule
                .forget(claim)
                .await
                .map_err(|error| error.to_string())?;
        }
        Ok(backed_up)
    }
}
