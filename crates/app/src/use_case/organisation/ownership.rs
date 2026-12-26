//! Whether the object store is this installation's own (issue #468), asked before the purge or the
//! collection deletes from it.
//!
//! The store holds a mark naming its installation, the highest repository id that installation
//! had issued, and a stamp. Each check chooses a new stamp, records it in the database as the one
//! it is about to write, writes it to the mark over the mark it read, then records it as the
//! mark's. Where a check was cut short before it recorded its stamp as the mark's, the next writes
//! that same stamp again, since the write cut short may yet reach the store. A database restored to an earlier point, or a copy of one that has checked since,
//! records an older stamp than the mark, and is refused until an operator takes the store over
//! ([`Ownership::take_over`]); so is a database that has issued fewer repository ids than the mark
//! records. A store with no mark and nothing else is marked on first asking; one that holds
//! objects but no mark is marked only by an operator ([`Ownership::claim`]), since its objects may
//! be another installation's.

use std::fmt;
use std::sync::Arc;

use crate::observability::STORE_REFUSALS;
use crate::port::driven::organisation::ownership::{
    Installation, InstallationCheck, Marked, OwnershipError, Recorded, Stamp, StoreMark,
    StoreMarker,
};

/// How many times a check reads the mark again where another wrote it between its read and its
/// write.
const ATTEMPTS: usize = 3;

/// Why nothing is deleted from the store.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum NotOwned {
    /// The mark names another installation.
    Another {
        /// The installation the mark names.
        installation: String,
    },
    /// What is where the mark goes is not a mark; carries why.
    Unreadable(String),
    /// The store holds objects but no mark.
    Unmarked,
    /// The mark holds a stamp the database does not record: the database was restored to an
    /// earlier point, or another database copied from this one checked the store since.
    Stamp,
    /// The database has issued fewer repository ids than the mark records.
    Behind {
        /// The highest repository id the database has issued.
        database: u64,
        /// The highest the mark records.
        mark: u64,
    },
    /// The database or the store did not answer, or the mark kept changing; carries why.
    Unavailable(String),
}

impl NotOwned {
    /// The reason as the refusals metric labels it.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Another { .. } => "another_installation",
            Self::Unreadable(_) => "unreadable_mark",
            Self::Unmarked => "unmarked",
            Self::Stamp => "stamp",
            Self::Behind { .. } => "database_behind",
            Self::Unavailable(_) => "unavailable",
        }
    }
}

impl fmt::Display for NotOwned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Another { installation } => write!(
                f,
                "the object store is marked as installation {installation}'s, not this one's"
            ),
            Self::Unreadable(why) => write!(f, "the object store's mark cannot be read: {why}"),
            Self::Unmarked => f.write_str(
                "the object store holds objects but no mark: once an operator has checked that \
                 they are this installation's, `codehub bucket claim` marks it",
            ),
            Self::Stamp => f.write_str(
                "the object store's mark was written by a check this database does not record: \
                 the database was restored to an earlier point, or a copy of it checked the store \
                 since; once an operator has stopped every other installation using the store, \
                 `codehub bucket claim --take-over` takes it over",
            ),
            Self::Behind { database, mark } => write!(
                f,
                "the database has issued repository ids up to {database}, and the object store's \
                 mark records {mark}: the database was restored to an earlier point, so its next \
                 repositories would take ids the store already holds; \
                 `codehub bucket claim --take-over` numbers them past the mark's"
            ),
            Self::Unavailable(why) => {
                write!(f, "whether the object store is this installation's: {why}")
            }
        }
    }
}

impl std::error::Error for NotOwned {}

impl From<OwnershipError> for NotOwned {
    fn from(error: OwnershipError) -> Self {
        Self::Unavailable(error.0)
    }
}

/// How [`Ownership::claim`] or [`Ownership::take_over`] ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Claimed {
    /// The store had no mark, and now holds this installation's.
    Marked,
    /// The store already held this installation's mark, and the database agreed with it.
    Already,
    /// The store held this installation's mark, which the database did not agree with; the
    /// database now numbers its repositories past the mark's, and the mark holds a new stamp.
    TakenOver,
}

/// What a check may do besides the usual.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Marks only a store that holds nothing.
    Check,
    /// Marks a store that holds objects but no mark.
    Claim,
    /// Besides, takes over a store whose mark this installation's database does not agree with.
    TakeOver,
}

/// Compares the database with the store's mark.
pub struct Ownership {
    /// The installation as its database records it.
    pub installation: Arc<dyn Installation>,
    /// The store's mark.
    pub marker: Arc<dyn StoreMarker>,
}

impl Ownership {
    /// Answers whether the store is this installation's, marking a store that holds nothing, and
    /// writes the mark again with a new stamp and the database's highest repository id. A refusal
    /// is counted by its reason.
    ///
    /// # Errors
    ///
    /// [`NotOwned`] where nothing may be deleted from the store.
    pub async fn check(&self) -> Result<(), NotOwned> {
        let checked = self.run(Mode::Check).await;
        if let Err(refused) = &checked {
            metrics::counter!(STORE_REFUSALS, "reason" => refused.label()).increment(1);
        }
        checked.map(|_| ())
    }

    /// Marks the store as this installation's, whatever it holds besides: the step an operator
    /// takes once they have checked that its objects are this installation's. A store already
    /// marked is checked as [`Ownership::check`] does.
    ///
    /// # Errors
    ///
    /// [`NotOwned`] where the store holds another installation's mark or one that cannot be
    /// read, or the database does not agree with this installation's own mark; the mark is left
    /// as it is.
    pub async fn claim(&self) -> Result<Claimed, NotOwned> {
        self.run(Mode::Claim).await
    }

    /// As [`Ownership::claim`], and takes over a store whose mark names this installation but
    /// which the database does not agree with: the step an operator takes once they have stopped
    /// every other installation using the store, such as a copy of the database. The database then
    /// numbers its next repositories past the highest the mark records.
    ///
    /// # Errors
    ///
    /// [`NotOwned`] where the store holds another installation's mark or one that cannot be read;
    /// the mark is left as it is.
    pub async fn take_over(&self) -> Result<Claimed, NotOwned> {
        self.run(Mode::TakeOver).await
    }

    /// Marks the store where it holds nothing at all, and answers whether it did; a store that
    /// holds a mark or objects is left as it is. What an installation does as it starts, so that
    /// the objects it writes before its first check are in a store already marked.
    ///
    /// # Errors
    ///
    /// [`NotOwned`] where the database or the store did not answer.
    pub async fn mark_if_empty(&self) -> Result<bool, NotOwned> {
        let mut check = self.installation.begin().await?;
        if self.marker.read().await? != Marked::Absent || self.marker.holds_objects().await? {
            return Ok(false);
        }
        let recorded = check.recorded().await?;
        mark_absent(check.as_mut(), self.marker.as_ref(), &recorded).await
    }

    async fn run(&self, mode: Mode) -> Result<Claimed, NotOwned> {
        let mut check = self.installation.begin().await?;
        for _ in 0..ATTEMPTS {
            // The mark before the database: a check that wrote both since is seen whole, or not.
            let marked = self.marker.read().await?;
            let mut recorded = check.recorded().await?;
            match marked {
                Marked::Absent => {
                    if mode == Mode::Check && self.marker.holds_objects().await? {
                        return Err(NotOwned::Unmarked);
                    }
                    if mark_absent(check.as_mut(), self.marker.as_ref(), &recorded).await? {
                        return Ok(Claimed::Marked);
                    }
                }
                Marked::Unreadable(why) => return Err(NotOwned::Unreadable(why)),
                Marked::Present(mark, version) => {
                    if mark.installation != recorded.id {
                        return Err(NotOwned::Another {
                            installation: mark.installation,
                        });
                    }
                    let agreed = agree(check.as_mut(), &recorded, &mark).await;
                    let claimed = match (agreed, mode) {
                        (Ok(()), _) => Claimed::Already,
                        (Err(NotOwned::Stamp | NotOwned::Behind { .. }), Mode::TakeOver) => {
                            check.skip_repositories(mark.highest_repository).await?;
                            recorded = check.recorded().await?;
                            Claimed::TakenOver
                        }
                        (Err(refused), _) => return Err(refused),
                    };
                    // A take-over writes a stamp of its own; any other check writes again the
                    // stamp a check cut short may yet write, so that its write, arriving late, is
                    // the stamp this one records.
                    let stamp = match claimed {
                        Claimed::TakenOver => fresh()?,
                        Claimed::Marked | Claimed::Already => {
                            unsettled(&recorded, Some(mark.stamp)).map_or_else(fresh, Ok)?
                        }
                    };
                    if !check.propose(recorded.next, stamp).await? {
                        continue;
                    }
                    let ours = StoreMark {
                        installation: recorded.id,
                        highest_repository: recorded.highest_repository,
                        stamp,
                    };
                    if self.marker.replace(&ours, &version).await? {
                        check.settle(stamp).await?;
                        return Ok(claimed);
                    }
                }
            }
        }
        Err(NotOwned::Unavailable(
            "the mark was written again each time it was read".to_owned(),
        ))
    }
}

/// Whether the database agrees with this installation's mark: it records the mark's stamp, and
/// has issued as many repository ids. A mark holding the stamp the database was about to write
/// was written by a check cut short before it recorded the stamp as the mark's; this records it.
async fn agree(
    check: &mut dyn InstallationCheck,
    recorded: &Recorded,
    mark: &StoreMark,
) -> Result<(), NotOwned> {
    if recorded.stamp != Some(mark.stamp) {
        if recorded.next != Some(mark.stamp) {
            return Err(NotOwned::Stamp);
        }
        check.settle(mark.stamp).await?;
    }
    if recorded.highest_repository < mark.highest_repository {
        return Err(NotOwned::Behind {
            database: recorded.highest_repository,
            mark: mark.highest_repository,
        });
    }
    Ok(())
}

/// Writes a mark where there is none, with a new stamp the database records first; answers
/// whether it did.
async fn mark_absent(
    check: &mut dyn InstallationCheck,
    marker: &dyn StoreMarker,
    recorded: &Recorded,
) -> Result<bool, NotOwned> {
    let stamp = unsettled(recorded, None).map_or_else(fresh, Ok)?;
    if !check.propose(recorded.next, stamp).await? {
        return Ok(false);
    }
    let ours = StoreMark {
        installation: recorded.id.clone(),
        highest_repository: recorded.highest_repository,
        stamp,
    };
    if !marker.create(&ours).await? {
        return Ok(false);
    }
    check.settle(stamp).await?;
    Ok(true)
}

/// The stamp the database records as about to be written where it is neither the mark's as the
/// database records it nor the one `marked` holds: a check proposed it and was cut short, its write
/// of the mark failing or timing out, and that write may yet reach the store.
fn unsettled(recorded: &Recorded, marked: Option<Stamp>) -> Option<Stamp> {
    recorded
        .next
        .filter(|next| recorded.stamp != Some(*next) && marked != Some(*next))
}

/// A stamp no check has chosen before.
fn fresh() -> Result<Stamp, NotOwned> {
    let mut bytes = [0_u8; 16];
    aws_lc_rs::rand::fill(&mut bytes)
        .map_err(|_| NotOwned::Unavailable("no random value for the stamp".to_owned()))?;
    Ok(Stamp(u128::from_be_bytes(bytes)))
}
