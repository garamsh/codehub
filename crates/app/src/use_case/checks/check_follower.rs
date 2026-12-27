//! Plans the checks of what arrives on `main`, following it from the position of each
//! repository (ADR 0118, ADR 0129).
//!
//! A landing moves `main` and waits for nothing here. The follower takes a repository whose
//! `main` is past its position and queues the checks of each changeset between the two, oldest
//! first, moving the position after each. A changeset whose checks cannot be queued leaves the
//! position before it, is logged, and is tried again once the claim lapses.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use ledger::domain::digest::CommitName;
use ledger::domain::field::Count;
use ledger::port::driven::landings::Landings;

use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::port::driven::checks::check_positions::{Behind, CheckPositions};
use crate::port::driven::checks::owed_checks::{OwedCheck, OwedChecks, OwedChecksError};
use crate::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError};
use crate::use_case::checks::post_land_checks::{PostLandChecks, PostLandChecksAdapters};
use crate::use_case::environment::BackgroundEnvironment;
use crate::use_case::ledger::landing_attempts::LandingAttempts;
use crate::use_case::organisation::relay::IDLE_WAIT;

/// How long a claim on a repository lasts without a changeset planned, and so how long a
/// repository whose planning failed waits to be tried again.
pub const LEASE: Duration = Duration::from_secs(60);

/// How many changesets are read of `main` at a time.
const PAGE: usize = 256;

/// How one pass ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pass {
    /// No repository was behind.
    Idle,
    /// The positions could not be claimed from.
    Unavailable,
    /// The checks of one repository are planned up to where its `main` was.
    Planned,
    /// The checks of one repository are not planned up to where its `main` was.
    Failed,
}

/// Plans the checks of what arrived on `main`.
pub struct CheckFollower<E> {
    positions: Arc<dyn CheckPositions>,
    owed: Arc<dyn OwedChecks>,
    log: Arc<dyn ChangesetLog>,
    landings: Arc<dyn Landings>,
    checks: PostLandChecks,
    environment: Arc<E>,
}

/// `duration` in whole seconds, as the positions count them.
fn seconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

impl<E> CheckFollower<E>
where
    E: BackgroundEnvironment + Send + Sync,
{
    /// A follower that plans through post-land checks over `adapters` and `attempts`.
    pub fn new(
        adapters: PostLandChecksAdapters,
        attempts: LandingAttempts,
        environment: Arc<E>,
    ) -> Self {
        Self {
            positions: Arc::clone(&adapters.positions),
            owed: Arc::clone(&adapters.owed),
            log: Arc::clone(&adapters.log),
            landings: Arc::clone(&adapters.landings),
            checks: PostLandChecks::new(adapters, attempts),
            environment,
        }
    }

    /// Follows `main` until the future is dropped.
    pub async fn run(&self) {
        loop {
            match self.pass().await {
                Pass::Idle | Pass::Unavailable => self.environment.sleep(IDLE_WAIT).await,
                Pass::Planned | Pass::Failed => {}
            }
        }
    }

    /// Claims one repository that is behind and plans it up to where its `main` is. A revert the
    /// planning leads to takes the time of this pass.
    pub async fn pass(&self) -> Pass {
        let now = self.environment.now();
        let behind = match self.positions.claim(now, seconds(LEASE)).await {
            Ok(Some(behind)) => behind,
            Ok(None) => return Pass::Idle,
            Err(error) => {
                self.environment.log(&format!("{error}"));
                return Pass::Unavailable;
            }
        };
        match self.follow(behind).await {
            Ok(()) => Pass::Planned,
            Err(error) => {
                self.environment.log(&format!(
                    "repository {}: the checks of `main` are not planned: {error}",
                    behind.repository
                ));
                Pass::Failed
            }
        }
    }

    async fn follow(&self, behind: Behind) -> Result<(), String> {
        let Behind {
            repository,
            mut planned,
            main,
        } = behind;
        let arrived = arrived::<ArrivedError>(&*self.log, &*self.owed, repository, planned, main)
            .await
            .map_err(|error| error.to_string())?;
        if let Some(off_main) = arrived.off_main {
            self.environment.log(&format!(
                "repository {repository}: the checks are planned up to {off_main}, which is not \
                 on `main`; only {main} is planned"
            ));
        }
        for changeset in arrived.changesets {
            let now = self.environment.now();
            let owed = OwedCheck {
                repository,
                changeset,
            };
            self.checks
                .queue_owed(owed, now)
                .await
                .map_err(|error| format!("changeset {changeset}: {error}"))?;
            let position = self.ledger_position(repository, changeset).await?;
            let moved = self
                .positions
                .advance(
                    repository,
                    planned,
                    changeset,
                    position,
                    now.saturating_add(seconds(LEASE)),
                )
                .await
                .map_err(|error| error.to_string())?;
            if !moved {
                // Another follower claimed it after this claim lapsed, and goes on from there.
                return Ok(());
            }
            planned = Some(changeset);
        }
        self.positions
            .release(repository)
            .await
            .map_err(|error| error.to_string())
    }

    /// The position of the ledger's move `changeset` arrived with, where one records it.
    async fn ledger_position(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<Option<i64>, String> {
        let repository = Count::new(repository.value()).map_err(|error| error.to_string())?;
        let position = self
            .landings
            .arrived_at(repository, &CommitName::Stored(*changeset.digest()))
            .await
            .map_err(|error| error.to_string())?;
        position
            .map(|position| i64::try_from(position.get()))
            .transpose()
            .map_err(|error| error.to_string())
    }
}

/// What is left to plan of a repository.
pub(crate) struct Arrived {
    /// The changesets to plan, oldest first.
    pub(crate) changesets: Vec<Address>,
    /// The position, where it is not on `main`.
    off_main: Option<Address>,
}

/// Why what arrived was not read.
#[derive(Debug)]
struct ArrivedError(String);

impl fmt::Display for ArrivedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<ChangesetLogError> for ArrivedError {
    fn from(error: ChangesetLogError) -> Self {
        Self(error.to_string())
    }
}

impl From<OwedChecksError> for ArrivedError {
    fn from(error: OwedChecksError) -> Self {
        Self(error.to_string())
    }
}

/// The changesets to plan of `repository`, whose position is `planned` and whose `main` is at
/// `main`. From a position, those on `main` after it; where the position is not on `main`, which
/// nothing here does, `main` alone. Without a position, those from the oldest changeset on `main`
/// that a landing still owes the checks of, and `main` alone where none is owed.
///
/// # Errors
///
/// The failure of the changeset log or of the owed checks.
pub(crate) async fn arrived<E>(
    log: &dyn ChangesetLog,
    owed: &dyn OwedChecks,
    repository: RepositoryId,
    planned: Option<Address>,
    main: Address,
) -> Result<Arrived, E>
where
    E: From<ChangesetLogError> + From<OwedChecksError>,
{
    let mut owed: BTreeSet<Address> = match planned {
        Some(_) => BTreeSet::new(),
        None => owed.of(repository).await?,
    };
    if planned.is_none() && owed.is_empty() {
        return Ok(Arrived {
            changesets: vec![main],
            off_main: None,
        });
    }
    let mut walked = Vec::new();
    // How many of `walked` are to be planned: up to the oldest owed one found so far.
    let mut due = 1;
    let mut head = Some(main);
    while let Some(from) = head {
        let page = log.first_parents(repository, from, PAGE).await?;
        head = page
            .last()
            .and_then(|(_, changeset)| changeset.parents.first().copied());
        for (id, _) in page {
            if Some(id) == planned {
                walked.reverse();
                return Ok(Arrived {
                    changesets: walked,
                    off_main: None,
                });
            }
            walked.push(id);
            if owed.remove(&id) {
                due = walked.len();
                if owed.is_empty() {
                    head = None;
                    break;
                }
            }
        }
    }
    if planned.is_some() {
        due = 1;
    }
    walked.truncate(due);
    walked.reverse();
    Ok(Arrived {
        changesets: walked,
        off_main: planned,
    })
}
