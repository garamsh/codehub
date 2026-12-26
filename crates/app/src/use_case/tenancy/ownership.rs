//! Whether the object store is this installation's own (issue #468), asked before the purge or the
//! collection deletes from it.
//!
//! The store holds a mark naming its installation and the highest repository id that installation
//! had issued. A store with no mark and nothing else is marked on first asking; one that holds
//! objects but no mark is marked only by an operator ([`Ownership::claim`]), since its objects may
//! be another installation's. A database whose highest repository id is below the mark's was
//! restored to an earlier point, and would hand out ids the store already holds under.

use std::fmt;
use std::sync::Arc;

use crate::observability::STORE_REFUSALS;
use crate::port::driven::tenancy::ownership::{
    Installation, Marked, OwnershipError, StoreMark, StoreMarker,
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
            Self::Behind { database, mark } => write!(
                f,
                "the database has issued repository ids up to {database}, and the object store's \
                 mark records {mark}: the database was restored to an earlier point, so its next \
                 repositories would take ids the store already holds"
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

/// How [`Ownership::claim`] ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Claimed {
    /// The store had no mark, and now holds this installation's.
    Marked,
    /// The store already held this installation's mark.
    Already,
}

/// Compares the database with the store's mark.
pub struct Ownership {
    /// The installation as its database records it.
    pub installation: Arc<dyn Installation>,
    /// The store's mark.
    pub marker: Arc<dyn StoreMarker>,
}

impl Ownership {
    /// Answers whether the store is this installation's, marking a store that holds nothing and
    /// raising the mark to the database's highest repository id. A refusal is counted by its
    /// reason.
    ///
    /// # Errors
    ///
    /// [`NotOwned`] where nothing may be deleted from the store.
    pub async fn check(&self) -> Result<(), NotOwned> {
        let checked = self.compare().await;
        if let Err(refused) = &checked {
            metrics::counter!(STORE_REFUSALS, "reason" => refused.label()).increment(1);
        }
        checked
    }

    async fn compare(&self) -> Result<(), NotOwned> {
        let installation = self.installation.id().await?;
        let highest = self.installation.highest_repository().await?;
        let ours = StoreMark {
            installation,
            highest_repository: highest,
        };
        for _ in 0..ATTEMPTS {
            match self.marker.read().await? {
                Marked::Absent => {
                    if self.marker.holds_objects().await? {
                        return Err(NotOwned::Unmarked);
                    }
                    if self.marker.create(&ours).await? {
                        return Ok(());
                    }
                }
                Marked::Unreadable(why) => return Err(NotOwned::Unreadable(why)),
                Marked::Present(mark, version) => {
                    if mark.installation != ours.installation {
                        return Err(NotOwned::Another {
                            installation: mark.installation,
                        });
                    }
                    if highest < mark.highest_repository {
                        return Err(NotOwned::Behind {
                            database: highest,
                            mark: mark.highest_repository,
                        });
                    }
                    if highest == mark.highest_repository
                        || self.marker.replace(&ours, &version).await?
                    {
                        return Ok(());
                    }
                }
            }
        }
        Err(NotOwned::Unavailable(
            "the mark was written again each time it was read".to_owned(),
        ))
    }

    /// Marks the store as this installation's, whatever it holds besides: the step an operator
    /// takes once they have checked that its objects are this installation's.
    ///
    /// # Errors
    ///
    /// [`NotOwned`] where the store holds another installation's mark or one that cannot be
    /// read, or the database is behind this installation's own mark; the mark is left as it is.
    pub async fn claim(&self) -> Result<Claimed, NotOwned> {
        let installation = self.installation.id().await?;
        let highest = self.installation.highest_repository().await?;
        let ours = StoreMark {
            installation,
            highest_repository: highest,
        };
        if let Marked::Absent = self.marker.read().await?
            && self.marker.create(&ours).await?
        {
            return Ok(Claimed::Marked);
        }
        self.compare().await.map(|()| Claimed::Already)
    }
}
