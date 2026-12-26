//! The purge: removes each deletion past its retention (ADR 0072), and each import abandoned
//! before it revealed its repository (ADR 0071).
//!
//! One repository at a time, under a lease: its images, its objects, its uploads under `incoming/`,
//! its package tarballs, its rows, and last the row that holds its name. An organisation's own rows
//! go after its last repository. Each step is safe to repeat, so a purge that fails or is stopped
//! is claimed again once its lease lapses.
//!
//! A repository is looked at twice (ADR 0113). The first look removes all but the row that holds
//! its name and records when it ended; the second, [`late_wait`] later, removes again what arrived
//! meanwhile, an upload under a grant that still stood or a put that was under way, and then frees
//! the name.
//!
//! Each pass first asks whether the object store is this installation's own ([`Ownership`]), whether
//! or not anything is due, so that the mark's stamp moves on soon after the database is backed up;
//! a store that is not leaves everything as it is, unclaimed.
//!
//! The images are the one step that goes by name in a store that knows no claim. So the holder also
//! keeps its own deadline, counted from its last successful renewal, and removes no image past it;
//! and it renews the claim right before each removal, since its clocks may have stood still while
//! it was not running, so that its deadline alone would not show the claim was lost.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::domain::organisation::deletion::Retention;
use crate::domain::organisation::name::{OrganisationName, RepositoryName};
use crate::domain::organisation::repository::RepositoryId;
use crate::port::driven::organisation::directory_purge::{
    Claim, ClaimToken, Condemned, DirectoryPurge, DueBefore,
};
use crate::port::driven::registry::package_tarballs::PackageTarballs;
use crate::port::driven::registry::repository_images::{Holding, RepositoryImages};
use crate::port::driven::store::incoming_uploads::IncomingUploads;
use crate::port::driven::store::object_store::ObjectStore;
use crate::use_case::environment::BackgroundEnvironment;
use crate::use_case::organisation::ownership::Ownership;
use crate::use_case::organisation::relay::within;

/// How long a claim lasts. It is renewed before each bounded step, and is also how long a purge
/// that failed waits before it is tried again.
pub const LEASE: Duration = Duration::from_secs(300);
/// How long [`Purger::run`] waits where there is nothing to purge.
pub const IDLE_WAIT: Duration = Duration::from_secs(10);
/// How often a claim is renewed during a step that has no bound of its own.
const RENEWAL: Duration = Duration::from_secs(100);
/// The longest one renewal may take; one that does not answer by then has failed.
const RENEWAL_LIMIT: Duration = Duration::from_secs(30);
/// How much sooner than the directory a holder takes its claim to lapse, for the difference between
/// its clock and that of the process that claims next.
const CLOCK_MARGIN: Duration = Duration::from_secs(30);
/// How long a put the server began before the first look may still be under way.
pub const LATE_PUT: Duration = Duration::from_secs(60 * 60);

/// How long after a repository's first look its second is due: until no grant given before the
/// first can still be used, and no put begun before it is still under way.
#[must_use]
pub fn late_wait(grant_expiry: Duration) -> Duration {
    LATE_PUT.max(grant_expiry)
}

/// How one pass ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Purged {
    /// Nothing was due.
    Idle,
    /// The directory could not be claimed from.
    Unavailable,
    /// What was claimed is gone.
    Removed,
    /// What the repository claimed held is removed, and it is looked at once more later.
    Looked,
    /// A step failed; what was claimed waits for its lease to lapse.
    Failed,
    /// The object store is not known to be this installation's, so nothing was claimed or
    /// removed.
    Refused,
}

/// Purges what is past its retention.
pub struct Purger<E> {
    /// What is due, its claim and its rows.
    pub directory: Arc<dyn DirectoryPurge>,
    /// The repositories' objects.
    pub objects: Arc<dyn ObjectStore>,
    /// The repositories' uploads not yet accepted.
    pub incoming: Arc<dyn IncomingUploads>,
    /// Whether the object store is this installation's own.
    pub ownership: Arc<Ownership>,
    /// The repositories' images; `None` where the deployment runs no registry.
    pub images: Option<Arc<dyn RepositoryImages>>,
    /// The repositories' package tarballs, every one of them, whether a row names it or not.
    pub tarballs: Arc<dyn PackageTarballs>,
    /// How long a deletion can be undeleted.
    pub retention: Retention,
    /// How long an import can record no progress before it is abandoned.
    pub abandoned_import: Duration,
    /// How long an upload or download grant lasts.
    pub grant_expiry: Duration,
    /// The time, a way to wait, and the log.
    pub environment: Arc<E>,
}

/// A step's failure, described for the log.
fn described(error: impl ToString) -> String {
    error.to_string()
}

fn seconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

/// A claim as its holder keeps it.
struct Held {
    claim: Claim,
    deadline: Mutex<Deadline>,
}

/// When a holder takes its claim to lapse: the earlier of the two, since a monotonic clock may stand
/// still while the machine is suspended, and the other may be set back.
#[derive(Clone, Copy)]
struct Deadline {
    monotonic: Duration,
    wall: i64,
}

impl<E> Purger<E>
where
    E: BackgroundEnvironment + Send + Sync,
{
    /// Purges until the future is dropped.
    pub async fn run(&self) {
        loop {
            match self.pass().await {
                Purged::Idle | Purged::Unavailable | Purged::Refused => {
                    self.environment.sleep(IDLE_WAIT).await;
                }
                Purged::Removed | Purged::Looked | Purged::Failed => {}
            }
        }
    }

    /// The deadline of a claim or renewal asked for now, which is before it is granted.
    fn deadline(&self) -> Deadline {
        let kept = LEASE.saturating_sub(CLOCK_MARGIN);
        Deadline {
            monotonic: self.environment.monotonic().saturating_add(kept),
            wall: self.environment.now().saturating_add(seconds(kept)),
        }
    }

    /// How much longer the claim is known to hold.
    fn remaining(&self, held: &Held) -> Duration {
        let deadline = *held.deadline.lock().unwrap_or_else(PoisonError::into_inner);
        let wall = deadline.wall.saturating_sub(self.environment.now());
        let monotonic = deadline
            .monotonic
            .saturating_sub(self.environment.monotonic());
        monotonic.min(Duration::from_secs(u64::try_from(wall).unwrap_or(0)))
    }

    /// Asks whether the store is this installation's, then claims one due deletion and removes it.
    pub async fn pass(&self) -> Purged {
        if let Err(refused) = self.ownership.check().await {
            self.environment
                .log(&format!("nothing is purged: {refused}"));
            return Purged::Refused;
        }
        let deadline = self.deadline();
        let now = self.environment.now();
        let due = DueBefore {
            deletion: self.retention.due_before(now),
            import_progress: now.saturating_sub(seconds(self.abandoned_import)),
            looked: now.saturating_sub(seconds(late_wait(self.grant_expiry))),
        };
        let claimed = self.directory.claim(due, now, seconds(LEASE)).await;
        let claim = match claimed {
            Ok(Some(claim)) => claim,
            Ok(None) => return Purged::Idle,
            Err(error) => {
                self.environment.log(&format!("{error}"));
                return Purged::Unavailable;
            }
        };
        let held = Held {
            claim,
            deadline: Mutex::new(deadline),
        };
        let token = held.claim.token;
        let removed = match &held.claim.condemned {
            Condemned::Repository {
                repository,
                organisation,
                name,
                looked,
            } => {
                self.repository(&held, *repository, token, organisation, name, *looked)
                    .await
            }
            Condemned::Organisation(organisation) => self
                .directory
                .remove_organisation(organisation, token)
                .await
                .map(|()| Purged::Removed)
                .map_err(described),
        };
        match removed {
            Ok(purged) => purged,
            Err(error) => {
                self.environment
                    .log(&format!("{} was not purged: {error}", held.claim.condemned));
                Purged::Failed
            }
        }
    }

    async fn renew(&self, held: &Held) -> Result<(), String> {
        let deadline = self.deadline();
        let renewal = self.directory.renew(&held.claim, seconds(LEASE));
        within(renewal, self.environment.sleep(RENEWAL_LIMIT))
            .await
            .ok_or("the renewal of its claim did not answer in time")?
            .map_err(described)?;
        *held.deadline.lock().unwrap_or_else(PoisonError::into_inner) = deadline;
        Ok(())
    }

    /// Images, objects, uploads, package tarballs, rows, then, at the second look, the
    /// repository's row: what finds the others goes last. The images are removed at the first look
    /// alone, since nothing grants them.
    async fn repository(
        &self,
        held: &Held,
        repository: RepositoryId,
        token: ClaimToken,
        organisation: &OrganisationName,
        name: &RepositoryName,
        looked: bool,
    ) -> Result<Purged, String> {
        if let (Some(images), false) = (&self.images, looked) {
            self.images(images.as_ref(), held, organisation, name)
                .await?;
        }
        loop {
            self.renew(held).await?;
            let removed = self.objects.remove_batch(repository).await;
            if removed.map_err(described)? == 0 {
                break;
            }
        }
        loop {
            self.renew(held).await?;
            let removed = self.incoming.remove_batch(repository).await;
            if removed.map_err(described)? == 0 {
                break;
            }
        }
        loop {
            self.renew(held).await?;
            let removed = self.tarballs.remove_batch(repository).await;
            if removed.map_err(described)? == 0 {
                break;
            }
        }
        loop {
            self.renew(held).await?;
            let removed = self.directory.remove_rows(repository, token).await;
            if removed.map_err(described)? == 0 {
                break;
            }
        }
        if looked {
            self.directory
                .remove_repository(repository, token)
                .await
                .map_err(described)?;
            return Ok(Purged::Removed);
        }
        self.directory
            .record_look(repository, token, self.environment.now())
            .await
            .map_err(described)?;
        Ok(Purged::Looked)
    }

    /// Removes the repository's images while its claim is renewed, and stops where it cannot be.
    async fn images(
        &self,
        images: &dyn RepositoryImages,
        held: &Held,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<(), String> {
        self.renew(held).await?;
        let lost = async {
            loop {
                self.environment.sleep(RENEWAL).await;
                if let Err(error) = self.renew(held).await {
                    self.environment.log(&error);
                    return;
                }
            }
        };
        let remaining = || -> Holding<'_> {
            Box::pin(async {
                match self.renew(held).await {
                    Ok(()) => self.remaining(held),
                    Err(error) => {
                        self.environment.log(&error);
                        Duration::ZERO
                    }
                }
            })
        };
        let removal = images.purge_repository(organisation, repository, &remaining);
        match within(removal, lost).await {
            Some(removed) => removed.map_err(described),
            None => Err("its claim could not be renewed".to_owned()),
        }
    }
}
