//! Where the ledger keeps its records.
//!
//! Each write fills in what the ledger owns (the term, a change's number, a version's number and
//! the change's generation, a move's position and the digest of the move before it) and keeps the
//! record with its digest. A write that notices the database is no longer the one its term was
//! taken in first records a takeover and raises the term (ADR 0115, "Generation and term").
//!
//! A write given an [`Attempt`] remembers it with what it did, in the same transaction. A repeat
//! waits for one still running and gets its outcome; the same id with other content is refused;
//! a write that did nothing is not remembered, so its repeat is judged afresh.

use crate::domain::body::Body;
use crate::domain::digest::{BodyDigest, EditsDigest};
use crate::domain::field::{Count, Id, Text, Unlisted};
use crate::domain::record::{
    ChangeRecord, Commit, MoveRecord, NewChange, NewMove, NewRemoval, NewSession, NewStatement,
    NewTakeover, NewVersion, Recorded, RemovalRecord, SessionRecord, StatementRecord,
    TakeoverRecord, VersionRecord, VersionRef,
};

/// An attempt id, unique for each principal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Attempt {
    /// The principal who asked.
    pub principal: Id,
    /// The id the principal gave the attempt.
    pub id: Id,
}

/// Why the ledger recorded nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LedgerError {
    /// The ref is not where the move expected it: where it is, none where it is not there.
    Moved {
        /// Where the ref points.
        current: Option<Commit>,
    },
    /// The change is not in the repository.
    NoSuchChange,
    /// The version is not in the change, or its commit is another.
    NoSuchVersion,
    /// The statement named is not in the change.
    NoSuchStatement,
    /// The body is not kept, or was removed already.
    NoSuchBody,
    /// The id of the statement or the session is taken.
    Taken,
    /// The bodies given are not those the record names by digest.
    Bodies,
    /// The permissions used say nobody's, which only a revert codehub makes by itself may.
    Nobodys,
    /// The attempt id was used for other content.
    AttemptReused,
    /// A word is not one of its field's list, or not one the statement's kind takes, or a field
    /// the statement's kind must have has none (ADR 0121).
    Unlisted(Unlisted),
    /// A count would reach 2^53.
    Exhausted,
    /// The store failed.
    Backend(String),
    /// The connection broke after a landing was sent, so whether it was recorded is not known.
    Unknown(String),
}

impl std::fmt::Display for LedgerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Moved { .. } => formatter.write_str("the ref is not where the move expected it"),
            Self::NoSuchChange => formatter.write_str("no such change"),
            Self::NoSuchVersion => formatter.write_str("no such version of the change"),
            Self::NoSuchStatement => formatter.write_str("no such statement in the change"),
            Self::NoSuchBody => formatter.write_str("no such body"),
            Self::Taken => formatter.write_str("the id is taken"),
            Self::Bodies => formatter.write_str("the bodies given are not those the record names"),
            Self::Nobodys => formatter.write_str("the permissions used do not say whose they were"),
            Self::AttemptReused => formatter.write_str("the attempt id was used for other content"),
            Self::Unlisted(unlisted) => unlisted.fmt(formatter),
            Self::Exhausted => formatter.write_str("a count would reach 2^53"),
            Self::Backend(reason) => write!(formatter, "the ledger's store failed: {reason}"),
            Self::Unknown(reason) => {
                write!(
                    formatter,
                    "the outcome of the landing is not known: {reason}"
                )
            }
        }
    }
}

impl std::error::Error for LedgerError {}

impl From<Unlisted> for LedgerError {
    fn from(unlisted: Unlisted) -> Self {
        Self::Unlisted(unlisted)
    }
}

/// A change with everything added to it, in order of generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeHistory {
    /// The change.
    pub change: Recorded<ChangeRecord>,
    /// Its versions.
    pub versions: Vec<Recorded<VersionRecord>>,
    /// Its statements.
    pub statements: Vec<Recorded<StatementRecord>>,
}

/// What is kept of a body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BodyState {
    /// The body.
    Kept(Body),
    /// It was removed, by this record.
    Removed(Box<Recorded<RemovalRecord>>),
}

/// The one row of an edits digest in a repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditsRow {
    /// The first version that had it, by the unique key and not by time.
    pub first: VersionRef,
    /// How many versions have it.
    pub count: Count,
}

/// The ledger's records.
#[async_trait::async_trait]
pub trait Ledger: Send + Sync {
    /// Opens a change, with a number never given before in its repository.
    ///
    /// # Errors
    ///
    /// [`LedgerError::Unlisted`], [`LedgerError::AttemptReused`], [`LedgerError::Exhausted`] or
    /// [`LedgerError::Backend`].
    async fn open_change(
        &self,
        attempt: Option<Attempt>,
        change: NewChange,
    ) -> Result<Recorded<ChangeRecord>, LedgerError>;

    /// Adds a version to its change, raising the change's generation, and counts it in the row
    /// of its edits.
    ///
    /// # Errors
    ///
    /// [`LedgerError::NoSuchChange`], [`LedgerError::NoSuchVersion`] for a `from` that is not
    /// recorded, [`LedgerError::Unlisted`], [`LedgerError::AttemptReused`], [`LedgerError::Exhausted`] or
    /// [`LedgerError::Backend`].
    async fn add_version(
        &self,
        attempt: Option<Attempt>,
        version: NewVersion,
    ) -> Result<Recorded<VersionRecord>, LedgerError>;

    /// Adds a statement to its change, raising the change's generation, and keeps the bodies it
    /// names.
    ///
    /// # Errors
    ///
    /// [`LedgerError::NoSuchChange`], [`LedgerError::NoSuchVersion`] or
    /// [`LedgerError::NoSuchStatement`] for what it is about or replaces, [`LedgerError::Taken`],
    /// [`LedgerError::Bodies`], [`LedgerError::Nobodys`], [`LedgerError::Unlisted`], [`LedgerError::AttemptReused`],
    /// [`LedgerError::Exhausted`] or [`LedgerError::Backend`].
    async fn add_statement(
        &self,
        attempt: Option<Attempt>,
        statement: NewStatement,
        bodies: Vec<Body>,
    ) -> Result<Recorded<StatementRecord>, LedgerError>;

    /// Records a work session.
    ///
    /// # Errors
    ///
    /// [`LedgerError::Taken`], [`LedgerError::Unlisted`], [`LedgerError::AttemptReused`] or
    /// [`LedgerError::Backend`].
    async fn record_session(
        &self,
        attempt: Option<Attempt>,
        session: NewSession,
    ) -> Result<Recorded<SessionRecord>, LedgerError>;

    /// Moves a ref from where the move expects it, at the next position, naming the move before
    /// it, and keeps the bodies it names.
    ///
    /// # Errors
    ///
    /// [`LedgerError::Moved`], [`LedgerError::Bodies`], [`LedgerError::Nobodys`], [`LedgerError::Unlisted`],
    /// [`LedgerError::AttemptReused`], [`LedgerError::Exhausted`] or [`LedgerError::Backend`].
    async fn record_move(
        &self,
        attempt: Option<Attempt>,
        movement: NewMove,
        bodies: Vec<Body>,
    ) -> Result<Recorded<MoveRecord>, LedgerError>;

    /// Removes a body, keeping its digest and this record of who removed it, and empties the
    /// request kept for the attempt whose statement named it, which held the body by its bytes;
    /// that attempt id is then refused, not recorded again.
    ///
    /// # Errors
    ///
    /// [`LedgerError::NoSuchBody`], [`LedgerError::Unlisted`] or [`LedgerError::Backend`].
    async fn remove_body(
        &self,
        removal: NewRemoval,
    ) -> Result<Recorded<RemovalRecord>, LedgerError>;

    /// Raises the term by the operator's command, as after loading a dump.
    ///
    /// # Errors
    ///
    /// [`LedgerError::Unlisted`], [`LedgerError::Exhausted`] or [`LedgerError::Backend`].
    async fn raise_term(
        &self,
        takeover: NewTakeover,
    ) -> Result<Recorded<TakeoverRecord>, LedgerError>;

    /// A change and everything added to it, none where it is not in the repository.
    ///
    /// # Errors
    ///
    /// [`LedgerError::Backend`].
    async fn change(
        &self,
        repository: Count,
        change: Count,
    ) -> Result<Option<ChangeHistory>, LedgerError>;

    /// The moves of a ref after `after`, in order of position.
    ///
    /// # Errors
    ///
    /// [`LedgerError::Backend`].
    async fn moves(
        &self,
        repository: Count,
        reference: &Text,
        after: Count,
    ) -> Result<Vec<Recorded<MoveRecord>>, LedgerError>;

    /// The move of a ref at `position`, none where it has none there.
    ///
    /// # Errors
    ///
    /// [`LedgerError::Backend`].
    async fn move_at(
        &self,
        repository: Count,
        reference: &Text,
        position: Count,
    ) -> Result<Option<Recorded<MoveRecord>>, LedgerError>;

    /// A work session, none where it is not recorded.
    ///
    /// # Errors
    ///
    /// [`LedgerError::Backend`].
    async fn session(
        &self,
        repository: Count,
        id: Id,
    ) -> Result<Option<Recorded<SessionRecord>>, LedgerError>;

    /// What is kept of a body, none where it was never kept.
    ///
    /// # Errors
    ///
    /// [`LedgerError::Backend`].
    async fn body(
        &self,
        repository: Count,
        digest: BodyDigest,
    ) -> Result<Option<BodyState>, LedgerError>;

    /// The row of an edits digest, none where no version had it.
    ///
    /// # Errors
    ///
    /// [`LedgerError::Backend`].
    async fn edits(
        &self,
        repository: Count,
        edits: EditsDigest,
    ) -> Result<Option<EditsRow>, LedgerError>;

    /// Every takeover, in order of term.
    ///
    /// # Errors
    ///
    /// [`LedgerError::Backend`].
    async fn takeovers(&self) -> Result<Vec<Recorded<TakeoverRecord>>, LedgerError>;
}
