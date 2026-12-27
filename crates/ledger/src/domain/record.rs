//! The records of the ledger and their digests (ADR 0115, "The form of a record").
//!
//! Each record is what its writer gave (`New…`) and what the ledger filled in when it recorded
//! it: the term, and a number, a generation or a position. Its digest is taken over its fields as
//! a JSON object in the bytes of RFC 8785.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::body::Body;
use super::canonical::{Object, Value};
use super::digest::{BodyDigest, CommitName, ContentDigest, EditsDigest, RecordDigest, sha256};
use super::field::{Bytes, Count, Id, List, Spelled, Text, Time, Unlisted, Word};
use super::who::Who;

/// The form of the records this build writes.
pub const FORM: Count = Count::ONE;

/// What every record but a takeover holds beside its own fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// The repository, by its id.
    pub repository: Count,
    /// When the server saw it.
    pub at: Time,
    /// Who it is by.
    pub who: Who,
}

/// The fields every record holds: `record`, `form`, `term`, `at` and, where they are known,
/// `repository` and `who`.
fn base(
    record: &str,
    term: Count,
    repository: Option<Count>,
    at: Time,
    who: Option<&Who>,
) -> Object {
    let mut object = Object::new();
    object.set("record", Value::Text(record.to_owned()));
    object.set("form", FORM.value());
    object.set_some("repository", repository.map(Count::value));
    object.set("term", term.value());
    object.set("at", at.value());
    object.set_some("who", who.map(Who::value));
    object
}

fn header(record: &str, term: Count, header: &Header) -> Object {
    base(
        record,
        term,
        Some(header.repository),
        header.at,
        Some(&header.who),
    )
}

/// A version of a change, by the change's number and the version's, in that order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VersionRef {
    /// The change.
    pub change: Count,
    /// The version.
    pub version: Count,
}

impl VersionRef {
    fn value(self) -> Value {
        let mut object = Object::new();
        object.set("change", self.change.value());
        object.set("version", self.version.value());
        Value::Object(object)
    }
}

/// A commit, by its name and its folder's digest; commits are in order of the name as it is
/// written, then the digest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Commit {
    /// The commit's name.
    pub name: CommitName,
    /// The digest of its folder.
    pub digest: ContentDigest,
}

impl Commit {
    fn value(self) -> Value {
        let mut object = Object::new();
        object.set("name", self.name.value());
        object.set("digest", self.digest.value());
        Value::Object(object)
    }
}

/// A change is opened, with its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewChange {
    /// The repository, when and who.
    pub header: Header,
    /// Its owner.
    pub owner: Id,
}

/// A change: one piece of work, with a number unique in its repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeRecord {
    /// The term it was recorded in.
    pub term: Count,
    /// Its number.
    pub change: Count,
    /// What its writer gave.
    pub given: NewChange,
}

impl NewChange {
    /// Whether every word is one of its list.
    ///
    /// # Errors
    ///
    /// [`Unlisted`] for the first that is not.
    pub fn spelled(&self) -> Result<(), Unlisted> {
        self.header.who.spelled()
    }
}

impl Record for ChangeRecord {
    fn value(&self) -> Value {
        let mut object = header("change", self.term, &self.given.header);
        object.set("change", self.change.value());
        object.set("owner", self.given.owner.value());
        Value::Object(object)
    }
}

/// How a version was made (ADR 0121).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// Sealed from a workspace.
    Sealed,
    /// Carried without a merge.
    Carried,
    /// Carried with a merge.
    Merged,
    /// Settled by hand.
    ByHand,
    /// Imported.
    Imported,
    /// A revert.
    Revert,
}

impl List for How {
    const FIELD: &'static str = "how";
    const ALL: &'static [Self] = &[
        Self::Sealed,
        Self::Carried,
        Self::Merged,
        Self::ByHand,
        Self::Imported,
        Self::Revert,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Sealed => "sealed",
            Self::Carried => "carried",
            Self::Merged => "merged",
            Self::ByHand => "by_hand",
            Self::Imported => "imported",
            Self::Revert => "revert",
        }
    }
}

/// How a version was made, and with what.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Made {
    /// How.
    pub how: Spelled<How>,
    /// The tool.
    pub tool: Option<Text>,
    /// The tool's version.
    pub tool_version: Option<Text>,
}

impl Made {
    fn value(&self) -> Value {
        let mut object = Object::new();
        object.set("how", self.how.value());
        if let Some(tool) = &self.tool {
            tool.set_in(&mut object, "tool");
        }
        if let Some(version) = &self.tool_version {
            version.set_in(&mut object, "tool_version");
        }
        Value::Object(object)
    }
}

/// A commit is put forward for a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewVersion {
    /// The repository, when and who.
    pub header: Header,
    /// The change.
    pub change: Count,
    /// The commit's name.
    pub name: CommitName,
    /// Its folder's digest.
    pub digest: ContentDigest,
    /// The digest of what it changes against its first parent; none where it changes nothing.
    pub edits: Option<EditsDigest>,
    /// How it was made.
    pub made: Made,
    /// The version it was carried from.
    pub from: Option<VersionRef>,
}

impl NewVersion {
    /// Whether every word is one of its list.
    ///
    /// # Errors
    ///
    /// [`Unlisted`] for the first that is not.
    pub fn spelled(&self) -> Result<(), Unlisted> {
        self.header.who.spelled()?;
        self.made.how.known().map(drop)
    }
}

/// A version of a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionRecord {
    /// The term it was recorded in.
    pub term: Count,
    /// The change's generation it made.
    pub generation: Count,
    /// Its number in the change, from 1.
    pub version: Count,
    /// The first version that had the same edits, itself where it was the first.
    pub first: Option<VersionRef>,
    /// What its writer gave.
    pub given: NewVersion,
}

impl Record for VersionRecord {
    fn value(&self) -> Value {
        let given = &self.given;
        let mut object = header("version", self.term, &given.header);
        object.set("change", given.change.value());
        object.set("generation", self.generation.value());
        object.set("version", self.version.value());
        object.set("name", given.name.value());
        object.set("digest", given.digest.value());
        object.set_some("edits", given.edits.as_ref().map(EditsDigest::value));
        object.set_some("first", self.first.map(VersionRef::value));
        object.set("made", given.made.value());
        object.set_some("from", given.from.map(VersionRef::value));
        Value::Object(object)
    }
}

impl VersionRecord {
    /// This version, by its change and number.
    #[must_use]
    pub const fn reference(&self) -> VersionRef {
        VersionRef {
            change: self.given.change,
            version: self.version,
        }
    }
}

/// What a statement is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum About {
    /// A version of the statement's change, by its number, its commit's name and its digest.
    Version {
        /// The version.
        version: Count,
        /// Its commit.
        commit: Commit,
    },
    /// A change.
    Change(Count),
    /// An earlier statement.
    Statement(Id),
}

impl About {
    fn value(&self) -> Value {
        let mut object = Object::new();
        match self {
            Self::Version { version, commit } => {
                object.set("version", version.value());
                object.set("name", commit.name.value());
                object.set("digest", commit.digest.value());
            }
            Self::Change(change) => object.set("change", change.value()),
            Self::Statement(id) => object.set("id", id.value()),
        }
        Value::Object(object)
    }
}

/// The kind of a statement. The list grows; an unknown kind is kept and fills nothing.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A check's conclusion.
    Check,
    /// An approval.
    Approve,
    /// A request to land exactly this version on a ref.
    Request,
    /// Takes back the statement it names.
    Withdraw,
    /// A revert.
    Revert,
    /// Who else may add versions.
    Share,
    /// The change is given up.
    Close,
    /// Split from, joined from, another attempt at.
    Relate,
    /// A kind this build does not know.
    Other(Word),
}

impl Kind {
    /// The kind's word.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Check => "check",
            Self::Approve => "approve",
            Self::Request => "request",
            Self::Withdraw => "withdraw",
            Self::Revert => "revert",
            Self::Share => "share",
            Self::Close => "close",
            Self::Relate => "relate",
            Self::Other(word) => word.as_str(),
        }
    }
}

impl From<Word> for Kind {
    fn from(word: Word) -> Self {
        match word.as_str() {
            "check" => Self::Check,
            "approve" => Self::Approve,
            "request" => Self::Request,
            "withdraw" => Self::Withdraw,
            "revert" => Self::Revert,
            "share" => Self::Share,
            "close" => Self::Close,
            "relate" => Self::Relate,
            _ => Self::Other(word),
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A statement's conclusion: an approval's, then the five of a check (ADR 0118, ADR 0121).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conclusion {
    /// An approval.
    Yes,
    /// The check passed.
    Passed,
    /// The check failed.
    Failed,
    /// The check ran out of time.
    TimedOut,
    /// The check was cancelled.
    Cancelled,
    /// The check could not be run.
    CouldNotRun,
}

impl List for Conclusion {
    const FIELD: &'static str = "conclusion";
    const ALL: &'static [Self] = &[
        Self::Yes,
        Self::Passed,
        Self::Failed,
        Self::TimedOut,
        Self::Cancelled,
        Self::CouldNotRun,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
            Self::CouldNotRun => "could_not_run",
        }
    }
}

impl Conclusion {
    /// Whether a statement of `kind` takes it: an approval only `yes`, a check only one of its
    /// five. The other kinds take none until each one's list is decided, since a word whose
    /// meaning is not decided cannot be taken out of a kept record.
    fn fits(self, kind: &Kind) -> bool {
        match kind {
            Kind::Approve => self == Self::Yes,
            Kind::Check => self != Self::Yes,
            Kind::Request
            | Kind::Withdraw
            | Kind::Revert
            | Kind::Share
            | Kind::Close
            | Kind::Relate
            | Kind::Other(_) => false,
        }
    }

    /// Whether a statement of `kind` must have one: an approval and a check do, so that one
    /// meaning has one digest and no check is kept without its result.
    fn required(kind: &Kind) -> bool {
        matches!(kind, Kind::Approve | Kind::Check)
    }
}

/// What a statement says: a conclusion, and a kind's own fields, which join it when the kind is
/// built. A field with no value is left out of the record, so a record written before a field was
/// added keeps its digest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Content {
    /// The conclusion.
    pub conclusion: Option<Spelled<Conclusion>>,
    /// The check's name (ADR 0129); this and the four below are a check's.
    pub check: Option<Text>,
    /// The folder that declares it; none for the root.
    pub path: Option<Text>,
    /// The digest of its definition.
    pub definition: Option<Text>,
    /// Its key, where the job had one.
    pub key: Option<Text>,
    /// The digest of the output kept of the run.
    pub report: Option<Text>,
}

impl Content {
    fn value(&self) -> Option<Value> {
        let mut object = Object::new();
        object.set_some("conclusion", self.conclusion.as_ref().map(Spelled::value));
        for (name, text) in [
            ("check", &self.check),
            ("path", &self.path),
            ("definition", &self.definition),
            ("key", &self.key),
            ("report", &self.report),
        ] {
            if let Some(text) = text {
                text.set_in(&mut object, name);
            }
        }
        object.into_value()
    }
}

/// Something said about recorded work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewStatement {
    /// The repository, when and who.
    pub header: Header,
    /// Its id.
    pub id: Id,
    /// The change it is added to.
    pub change: Count,
    /// What it is about.
    pub about: About,
    /// Its kind.
    pub kind: Kind,
    /// What it says.
    pub content: Content,
    /// The statement it replaces: an earlier result of the same check on the same version.
    pub replaces: Option<Id>,
    /// Its body, by digest.
    pub body: Option<BodyDigest>,
    /// The permissions it used, a body by digest.
    pub used: Option<BodyDigest>,
    /// The speaker's own signature. Nothing fills it yet.
    pub signature: Option<Bytes>,
    /// An outside timestamp. Nothing fills it yet.
    pub timestamp: Option<Bytes>,
}

impl NewStatement {
    /// Whether every word is one of its list, and the conclusion one its kind takes, present
    /// where its kind must have one.
    ///
    /// # Errors
    ///
    /// [`Unlisted`] for the first that is not.
    pub fn spelled(&self) -> Result<(), Unlisted> {
        self.header.who.spelled()?;
        match &self.content.conclusion {
            Some(conclusion) => {
                let known = conclusion.known()?;
                if !known.fits(&self.kind) {
                    return Err(Unlisted::new(Conclusion::FIELD, known.as_str()));
                }
            }
            None if Conclusion::required(&self.kind) => {
                return Err(Unlisted::missing(Conclusion::FIELD));
            }
            None => {}
        }
        Ok(())
    }
}

/// A statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatementRecord {
    /// The term it was recorded in.
    pub term: Count,
    /// The change's generation it made.
    pub generation: Count,
    /// What its writer gave.
    pub given: NewStatement,
}

impl Record for StatementRecord {
    fn value(&self) -> Value {
        let given = &self.given;
        let mut object = header("statement", self.term, &given.header);
        object.set("id", given.id.value());
        object.set("change", given.change.value());
        object.set("generation", self.generation.value());
        object.set("about", given.about.value());
        object.set("kind", Value::Text(given.kind.as_str().to_owned()));
        object.set_some("content", given.content.value());
        object.set_some("replaces", given.replaces.as_ref().map(Id::value));
        object.set_some("body", given.body.as_ref().map(BodyDigest::value));
        object.set_some("used", given.used.as_ref().map(BodyDigest::value));
        object.set_some("signature", given.signature.as_ref().map(Bytes::value));
        object.set_some("timestamp", given.timestamp.as_ref().map(Bytes::value));
        Value::Object(object)
    }
}

/// Who vouches for a session field's value (ADR 0121).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VouchedBy {
    /// The server saw it.
    Server,
    /// The machine running the agent stated it.
    Machine,
    /// The agent said it of itself.
    Agent,
}

impl List for VouchedBy {
    const FIELD: &'static str = "vouched_by";
    const ALL: &'static [Self] = &[Self::Server, Self::Machine, Self::Agent];

    fn as_str(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Machine => "machine",
            Self::Agent => "agent",
        }
    }
}

/// A session field's value and who vouches for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vouched<T> {
    /// The value.
    pub value: T,
    /// Who vouches for it.
    pub vouched_by: Spelled<VouchedBy>,
}

impl<T> Vouched<T> {
    fn value(&self, write: impl FnOnce(&T, &mut Object)) -> Value {
        let mut object = Object::new();
        write(&self.value, &mut object);
        object.set("vouched_by", self.vouched_by.value());
        Value::Object(object)
    }
}

/// One agent's or tool's stretch of work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewSession {
    /// The repository, when and who.
    pub header: Header,
    /// Its id.
    pub id: Id,
    /// Who asked for it.
    pub asked_by: Option<Vouched<Id>>,
    /// Who may steer it, in order of their ids.
    pub steered_by: Option<Vouched<BTreeSet<Id>>>,
    /// The session it was started from.
    pub parent: Option<Vouched<Id>>,
    /// The model.
    pub model: Option<Vouched<Text>>,
    /// The model's version.
    pub model_version: Option<Vouched<Text>>,
    /// The tool.
    pub tool: Option<Vouched<Text>>,
    /// The tool's version.
    pub tool_version: Option<Vouched<Text>>,
    /// The versions of source handed out to it.
    pub sources: Option<Vouched<BTreeSet<Commit>>>,
}

impl NewSession {
    /// Whether every word is one of its list.
    ///
    /// # Errors
    ///
    /// [`Unlisted`] for the first that is not.
    pub fn spelled(&self) -> Result<(), Unlisted> {
        self.header.who.spelled()?;
        let vouched_by = [
            self.asked_by.as_ref().map(|vouched| &vouched.vouched_by),
            self.steered_by.as_ref().map(|vouched| &vouched.vouched_by),
            self.parent.as_ref().map(|vouched| &vouched.vouched_by),
            self.model.as_ref().map(|vouched| &vouched.vouched_by),
            self.model_version
                .as_ref()
                .map(|vouched| &vouched.vouched_by),
            self.tool.as_ref().map(|vouched| &vouched.vouched_by),
            self.tool_version
                .as_ref()
                .map(|vouched| &vouched.vouched_by),
            self.sources.as_ref().map(|vouched| &vouched.vouched_by),
        ];
        for word in vouched_by.into_iter().flatten() {
            word.known()?;
        }
        Ok(())
    }
}

/// A work session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRecord {
    /// The term it was recorded in.
    pub term: Count,
    /// What its writer gave.
    pub given: NewSession,
}

fn vouched_id(value: Option<&Vouched<Id>>) -> Option<Value> {
    value.map(|vouched| vouched.value(|id, object| object.set("value", id.value())))
}

fn vouched_text(value: Option<&Vouched<Text>>) -> Option<Value> {
    value.map(|vouched| vouched.value(|text, object| text.set_in(object, "value")))
}

impl Record for SessionRecord {
    fn value(&self) -> Value {
        let given = &self.given;
        let mut object = header("session", self.term, &given.header);
        object.set("id", given.id.value());
        object.set_some("asked_by", vouched_id(given.asked_by.as_ref()));
        object.set_some(
            "steered_by",
            given.steered_by.as_ref().map(|vouched| {
                vouched.value(|ids, object| {
                    object.set_list("value", ids.iter().map(Id::value).collect());
                })
            }),
        );
        object.set_some("parent", vouched_id(given.parent.as_ref()));
        object.set_some("model", vouched_text(given.model.as_ref()));
        object.set_some("model_version", vouched_text(given.model_version.as_ref()));
        object.set_some("tool", vouched_text(given.tool.as_ref()));
        object.set_some("tool_version", vouched_text(given.tool_version.as_ref()));
        object.set_some(
            "sources",
            given.sources.as_ref().map(|vouched| {
                vouched.value(|sources, object| {
                    object.set_list(
                        "value",
                        sources.iter().map(|source| source.value()).collect(),
                    );
                })
            }),
        );
        Value::Object(object)
    }
}

/// A ref at a position; in order of the ref's bytes, then the position.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RefPosition {
    /// The ref.
    pub reference: Text,
    /// Its position.
    pub position: Count,
}

impl RefPosition {
    pub(super) fn value(&self) -> Value {
        let mut object = Object::new();
        self.reference.set_in(&mut object, "ref");
        object.set("position", self.position.value());
        Value::Object(object)
    }
}

/// The generation of a change a move read; in order of the change, then the generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ChangeGeneration {
    /// The change.
    pub change: Count,
    /// Its generation.
    pub generation: Count,
}

/// The count of an edits row a move read; in order of the edits, then the count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct EditsRead {
    /// The edits.
    pub edits: EditsDigest,
    /// The row's count.
    pub count: Count,
}

/// A ref is pointed somewhere else, made or deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewMove {
    /// The repository, when and who asked for it.
    pub header: Header,
    /// The ref.
    pub reference: Text,
    /// Where it pointed before; none where it is made.
    pub before: Option<Commit>,
    /// Where it points after; none where it is deleted.
    pub after: Option<Commit>,
    /// The changes that arrive.
    pub arrived: BTreeSet<VersionRef>,
    /// Those that leave, where the ref goes back.
    pub left: BTreeSet<VersionRef>,
    /// The landing it undoes, where it is a revert.
    pub undoes: Option<RefPosition>,
    /// What carried it out.
    pub carried_by: Option<Who>,
    /// The position of the rules it was judged by.
    pub rules: Option<Count>,
    /// The version of the judge's meaning.
    pub judge: Option<Count>,
    /// The statements, by their digests, that filled each requirement: each requirement once,
    /// in the order of its bytes (ADR 0121).
    pub filled: BTreeMap<Text, BTreeSet<RecordDigest>>,
    /// The generation of each change it read.
    pub generations: BTreeSet<ChangeGeneration>,
    /// The count of each edits row it read.
    pub edits_read: BTreeSet<EditsRead>,
    /// The position of each other ref it read.
    pub refs: BTreeSet<RefPosition>,
    /// The permissions it used, a body by digest.
    pub used: Option<BodyDigest>,
}

impl NewMove {
    /// Whether every word is one of its list.
    ///
    /// # Errors
    ///
    /// [`Unlisted`] for the first that is not.
    pub fn spelled(&self) -> Result<(), Unlisted> {
        self.header.who.spelled()?;
        self.carried_by.as_ref().map_or(Ok(()), Who::spelled)
    }
}

/// A move of a ref.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveRecord {
    /// The term it was recorded in.
    pub term: Count,
    /// Its position on the ref, counted without gaps from 1.
    pub position: Count,
    /// The digest of the move before it.
    pub previous: Option<RecordDigest>,
    /// What its writer gave.
    pub given: NewMove,
}

impl Record for MoveRecord {
    fn value(&self) -> Value {
        let given = &self.given;
        let mut object = header("move", self.term, &given.header);
        given.reference.set_in(&mut object, "ref");
        object.set("position", self.position.value());
        object.set_some("before", given.before.map(Commit::value));
        object.set_some("after", given.after.map(Commit::value));
        object.set_some("previous", self.previous.as_ref().map(RecordDigest::value));
        object.set_list(
            "arrived",
            given
                .arrived
                .iter()
                .copied()
                .map(VersionRef::value)
                .collect(),
        );
        object.set_list(
            "left",
            given.left.iter().copied().map(VersionRef::value).collect(),
        );
        object.set_some("undoes", given.undoes.as_ref().map(RefPosition::value));
        object.set_some("carried_by", given.carried_by.as_ref().map(Who::value));
        object.set_some(
            "rules",
            given.rules.map(|position| {
                let mut rules = Object::new();
                rules.set("position", position.value());
                Value::Object(rules)
            }),
        );
        object.set_some("judge", given.judge.map(Count::value));
        object.set_list(
            "filled",
            given
                .filled
                .iter()
                .map(|(requirement, statements)| {
                    let mut inner = Object::new();
                    requirement.set_in(&mut inner, "requirement");
                    inner.set_list(
                        "statements",
                        statements.iter().map(RecordDigest::value).collect(),
                    );
                    Value::Object(inner)
                })
                .collect(),
        );
        object.set_list(
            "generations",
            given
                .generations
                .iter()
                .map(|read| {
                    let mut inner = Object::new();
                    inner.set("change", read.change.value());
                    inner.set("generation", read.generation.value());
                    Value::Object(inner)
                })
                .collect(),
        );
        object.set_list(
            "edits_read",
            given
                .edits_read
                .iter()
                .map(|read| {
                    let mut inner = Object::new();
                    inner.set("edits", read.edits.value());
                    inner.set("count", read.count.value());
                    Value::Object(inner)
                })
                .collect(),
        );
        object.set_list("refs", given.refs.iter().map(RefPosition::value).collect());
        object.set_some("used", given.used.as_ref().map(BodyDigest::value));
        Value::Object(object)
    }
}

/// Why a body was removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Reason {
    /// It held a secret.
    Secret,
    /// It held a person's data.
    Personal,
    /// A legal reason.
    Legal,
    /// Another reason.
    Other,
}

impl Reason {
    /// The reason's word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Secret => "secret",
            Self::Personal => "personal",
            Self::Legal => "legal",
            Self::Other => "other",
        }
    }

    /// The reason a word names, if it names one.
    #[must_use]
    pub fn from_word(word: &str) -> Option<Self> {
        [Self::Secret, Self::Personal, Self::Legal, Self::Other]
            .into_iter()
            .find(|reason| reason.as_str() == word)
    }
}

/// A body is removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewRemoval {
    /// The repository, when and who removed it.
    pub header: Header,
    /// The body, by its digest.
    pub of: BodyDigest,
    /// Why.
    pub reason: Reason,
}

impl NewRemoval {
    /// Whether every word is one of its list.
    ///
    /// # Errors
    ///
    /// [`Unlisted`] for the first that is not.
    pub fn spelled(&self) -> Result<(), Unlisted> {
        self.header.who.spelled()
    }
}

/// The removal of a body: its digest stays, with this record of who removed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemovalRecord {
    /// The term it was recorded in.
    pub term: Count,
    /// What its writer gave.
    pub given: NewRemoval,
}

impl Record for RemovalRecord {
    fn value(&self) -> Value {
        let mut object = header("removal", self.term, &self.given.header);
        object.set("of", self.given.of.value());
        object.set("reason", Value::Text(self.given.reason.as_str().to_owned()));
        Value::Object(object)
    }
}

/// Why the term rose (ADR 0121).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// The ledger saw a timeline of the database other than the one its term was taken in: a
    /// promotion or a restore from an archive, which it cannot tell apart.
    Timeline,
    /// The operator's command.
    Command,
}

impl List for Cause {
    const FIELD: &'static str = "cause";
    const ALL: &'static [Self] = &[Self::Timeline, Self::Command];

    fn as_str(self) -> &'static str {
        match self {
            Self::Timeline => "timeline",
            Self::Command => "command",
        }
    }
}

/// Another server took over, a database was restored, or the operator raised the term.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewTakeover {
    /// When.
    pub at: Time,
    /// Who raised it, where someone did.
    pub who: Option<Who>,
    /// Why.
    pub cause: Spelled<Cause>,
}

impl NewTakeover {
    /// The takeover the ledger records by itself where the database's timeline is not the one
    /// its term was taken in.
    #[must_use]
    pub const fn timeline(at: Time) -> Self {
        Self {
            at,
            who: None,
            cause: Spelled::Known(Cause::Timeline),
        }
    }

    /// Whether every word is one of its list.
    ///
    /// # Errors
    ///
    /// [`Unlisted`] for the first that is not.
    pub fn spelled(&self) -> Result<(), Unlisted> {
        if let Some(who) = &self.who {
            who.spelled()?;
        }
        self.cause.known().map(drop)
    }
}

/// A takeover: the term rises.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakeoverRecord {
    /// The new term.
    pub term: Count,
    /// The term it follows.
    pub before: Count,
    /// What its writer gave.
    pub given: NewTakeover,
}

impl Record for TakeoverRecord {
    fn value(&self) -> Value {
        let given = &self.given;
        let mut object = base("takeover", self.term, None, given.at, given.who.as_ref());
        object.set("before", self.before.value());
        object.set("cause", given.cause.value());
        Value::Object(object)
    }
}

/// A record: a JSON object of named fields, with its digest over them.
pub trait Record: Clone {
    /// The record as a JSON object.
    fn value(&self) -> Value;

    /// The record's digest, `record-v1`.
    fn digest(&self) -> RecordDigest {
        RecordDigest::of(&self.value())
    }
}

/// A record as it was kept, with the digest kept beside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recorded<R> {
    /// The record.
    pub record: R,
    /// The digest kept with it.
    pub digest: RecordDigest,
}

impl<R: Record> Recorded<R> {
    /// The record with the digest its fields give.
    pub fn new(record: R) -> Self {
        let digest = record.digest();
        Self { record, digest }
    }

    /// Whether the digest kept is the one its fields give.
    pub fn holds(&self) -> bool {
        self.record.digest() == self.digest
    }
}

/// The digest that tells one request from another under an attempt id, taken over what its caller
/// sent and nothing the server fills in, so that the same request sent again after a broken
/// connection gives the same digest (ADR 0115, "asks again with the same attempt id"). Left out
/// are the term and a number, a generation or a position the ledger gives; when the server saw it,
/// when it verified who it was, and when they last signed in and whether for this, since they may
/// have signed in again before asking again; the id the server gave a statement or a session; the
/// permissions it used, which may have changed between the two; and for a move what it was judged
/// by and what carried it out. A body counts by the SHA-256 of its bytes, since its digest holds
/// random bytes drawn again for each request; the ledger empties the digest when the body is
/// removed, so a removed body cannot be guessed from it. Who it is by counts: the principal, the
/// bot, the session, the method and issuer they were verified by, and the scope.
pub trait Request {
    /// The request's digest, with `bodies` the bodies sent with it.
    fn request(&self, bodies: &[Body]) -> RecordDigest;
}

/// The request's digest of `record`, the record it would make, without `own`, the fields of it
/// beyond those every record has that the server fills in, and with `body` by its bytes.
fn request(record: Value, own: &[&str], body: Option<&Body>) -> RecordDigest {
    let mut record = record;
    if let Value::Object(object) = &mut record {
        for name in ["term", "at", "used"].iter().chain(own) {
            object.remove(name);
        }
        if let Some(Value::Object(who)) = object.get_mut("who")
            && let Some(Value::Object(proof)) = who.get_mut("proof")
        {
            for name in ["verified_at", "signed_in_at", "for_this"] {
                proof.remove(name);
            }
        }
        if let Some(body) = body {
            object.set("body", Bytes(sha256(&[body.bytes()]).to_vec()).value());
        }
    }
    RecordDigest::of(&record)
}

impl Request for NewChange {
    fn request(&self, _bodies: &[Body]) -> RecordDigest {
        let record = ChangeRecord {
            term: Count::ZERO,
            change: Count::ZERO,
            given: self.clone(),
        };
        request(record.value(), &["change"], None)
    }
}

impl Request for NewVersion {
    fn request(&self, _bodies: &[Body]) -> RecordDigest {
        let record = VersionRecord {
            term: Count::ZERO,
            generation: Count::ZERO,
            version: Count::ZERO,
            first: None,
            given: self.clone(),
        };
        request(record.value(), &["generation", "version"], None)
    }
}

impl Request for NewStatement {
    fn request(&self, bodies: &[Body]) -> RecordDigest {
        let record = StatementRecord {
            term: Count::ZERO,
            generation: Count::ZERO,
            given: self.clone(),
        };
        let body = self
            .body
            .and_then(|named| bodies.iter().find(|body| body.digest() == named));
        request(record.value(), &["generation", "id"], body)
    }
}

impl Request for NewSession {
    fn request(&self, _bodies: &[Body]) -> RecordDigest {
        let record = SessionRecord {
            term: Count::ZERO,
            given: self.clone(),
        };
        request(record.value(), &["id"], None)
    }
}

impl Request for NewMove {
    fn request(&self, _bodies: &[Body]) -> RecordDigest {
        let record = MoveRecord {
            term: Count::ZERO,
            position: Count::ZERO,
            previous: None,
            given: self.clone(),
        };
        request(
            record.value(),
            &[
                "position",
                "previous",
                "carried_by",
                "rules",
                "judge",
                "filled",
                "generations",
                "edits_read",
                "refs",
            ],
            None,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::body::tests::vector_used;
    use crate::domain::digest::EditsDigest;
    use crate::domain::who::{Actor, Proof};

    fn principal() -> Id {
        "01890a5d-ac96-774b-bcce-b302099a8057".parse().unwrap()
    }

    /// The approval of ADR 0115's test vector.
    fn vector_statement() -> StatementRecord {
        StatementRecord {
            term: Count::ONE,
            generation: Count::new(3).unwrap(),
            given: NewStatement {
                header: Header {
                    repository: Count::new(7).unwrap(),
                    at: "2026-01-02T03:04:05.000007Z".parse().unwrap(),
                    who: Who {
                        proof: Some(Proof {
                            method: "bearer".parse().unwrap(),
                            issuer: Text::from("https://id.example.invalid"),
                            verified_at: "2026-01-02T03:04:05.000006Z".parse().unwrap(),
                            signed_in_at: None,
                            for_this: false,
                        }),
                        ..Who::principal(principal())
                    },
                },
                id: "01890a5d-ac96-774b-bcce-b302099a8058".parse().unwrap(),
                change: Count::new(12).unwrap(),
                about: About::Version {
                    version: Count::ONE,
                    commit: Commit {
                        name: "git-sha1:522f3f1af43f0f7bf104241c5b063b4db046ba94"
                            .parse()
                            .unwrap(),
                        digest: "digest-v1:e051c8c5489d63e7082b19f8f534c40da254d0516da0405bb49aa6f1f48223eb"
                            .parse()
                            .unwrap(),
                    },
                },
                kind: Kind::Approve,
                content: Content {
                    conclusion: Some("yes".parse().unwrap()),
                    ..Content::default()
                },
                replaces: None,
                body: Some(Body::new([0x11; 32], b"Looks right.".to_vec()).digest()),
                used: Some(Body::new([0x22; 32], vector_used().bytes()).digest()),
                signature: None,
                timestamp: None,
            },
        }
    }

    #[test]
    fn gives_the_record_test_vector_of_adr_0115_with_its_ids() {
        let record = vector_statement();
        assert_eq!(
            String::from_utf8(record.value().canonical()).unwrap(),
            "{\"about\":{\"digest\":\"digest-v1:e051c8c5489d63e7082b19f8f534c40da254d0516da0405bb49aa6f1f48223eb\",\"name\":\"git-sha1:522f3f1af43f0f7bf104241c5b063b4db046ba94\",\"version\":1},\"at\":\"2026-01-02T03:04:05.000007Z\",\"body\":\"body-v1:0321201a704ff74418b54c0c0a8ae4d7ab460f18b4afe69be30649282732b6ba\",\"change\":12,\"content\":{\"conclusion\":\"yes\"},\"form\":1,\"generation\":3,\"id\":\"01890a5d-ac96-774b-bcce-b302099a8058\",\"kind\":\"approve\",\"record\":\"statement\",\"repository\":7,\"term\":1,\"used\":\"body-v1:2899e2e760228f3b37d0275448f9735df59c9f0a08a86de14b72fad297a9fd66\",\"who\":{\"principal\":\"01890a5d-ac96-774b-bcce-b302099a8057\",\"proof\":{\"for_this\":false,\"issuer\":\"https://id.example.invalid\",\"method\":\"bearer\",\"verified_at\":\"2026-01-02T03:04:05.000006Z\"}}}"
        );
        assert_eq!(
            record.digest().to_string(),
            "record-v1:e6831a740e275de86564e3683179320f43dc69b6113a6d50de420817b49d310c"
        );
    }

    /// A check's fields are written under `content`, and a record without them, as the approval
    /// above, is written as it was before they were added.
    #[test]
    fn writes_a_checks_fields_under_content() {
        let mut record = vector_statement();
        record.given.kind = Kind::Check;
        record.given.content = Content {
            conclusion: Some("passed".parse().unwrap()),
            check: Some(Text::from("unit")),
            path: Some(Text::new(b"lib/\xff".to_vec())),
            definition: Some(Text::from("definition-v1:00")),
            key: Some(Text::from("key-v1:11")),
            report: Some(Text::from("report-v1:22")),
        };
        let written = String::from_utf8(record.value().canonical()).unwrap();
        assert!(
            written.contains(
                "\"content\":{\"check\":\"unit\",\"conclusion\":\"passed\",\"definition\":\"definition-v1:00\",\"key\":\"key-v1:11\",\"path\":\"lib/\u{fffd}\",\"path_base64\":\"bGliL/8=\",\"report\":\"report-v1:22\"}"
            ),
            "{written}"
        );
    }

    #[test]
    fn a_changed_field_changes_the_digest_and_a_kept_digest_no_longer_holds() {
        let kept = Recorded::new(vector_statement());
        assert!(kept.holds());
        let mut changed = kept.clone();
        changed.record.given.content.conclusion = Some("no".parse().unwrap());
        assert!(!changed.holds());
        assert_ne!(changed.record.digest(), kept.digest);
    }

    #[test]
    fn an_unknown_kind_is_kept_as_its_word() {
        let word: Word = "endorse".parse().unwrap();
        assert_eq!(Kind::from(word.clone()), Kind::Other(word));
        assert_eq!(
            Kind::from("approve".parse::<Word>().unwrap()),
            Kind::Approve
        );
        let mut record = vector_statement();
        record.given.kind = Kind::from("endorse".parse::<Word>().unwrap());
        assert!(
            String::from_utf8(record.value().canonical())
                .unwrap()
                .contains("\"kind\":\"endorse\"")
        );
    }

    #[test]
    fn a_takeover_has_no_repository_and_names_the_term_it_follows() {
        let record = TakeoverRecord {
            term: Count::new(2).unwrap(),
            before: Count::ONE,
            given: NewTakeover::timeline("2026-01-02T03:04:05.000007Z".parse().unwrap()),
        };
        assert_eq!(
            String::from_utf8(record.value().canonical()).unwrap(),
            "{\"at\":\"2026-01-02T03:04:05.000007Z\",\"before\":1,\"cause\":\"timeline\",\"form\":1,\"record\":\"takeover\",\"term\":2}"
        );
    }

    #[test]
    fn the_request_of_a_repeat_is_the_same_whatever_the_ledger_filled_in() {
        let statement = vector_statement();
        let mut later = statement.clone();
        later.term = Count::new(5).unwrap();
        later.generation = Count::new(9).unwrap();
        assert_eq!(statement.given.request(&[]), later.given.request(&[]));
        let mut other = statement.given.clone();
        other.content.conclusion = None;
        assert_ne!(other.request(&[]), statement.given.request(&[]));
    }

    /// The vector's approval sent again after signing in afresh for it: the server saw it and
    /// verified who it was later, gave it another id, drew other random bytes for its body, and
    /// found other permissions.
    fn sent_again(first: &NewStatement) -> (NewStatement, Body) {
        let body = Body::new([0x33; 32], b"Looks right.".to_vec());
        let mut again = first.clone();
        again.header.at = "2026-01-02T03:04:06.000007Z".parse().unwrap();
        if let Some(proof) = &mut again.header.who.proof {
            proof.verified_at = "2026-01-02T03:04:06.000006Z".parse().unwrap();
            proof.signed_in_at = Some("2026-01-02T03:04:06.000005Z".parse().unwrap());
            proof.for_this = true;
        }
        again.id = "01890a5d-ac96-774b-bcce-b302099a8059".parse().unwrap();
        again.body = Some(body.digest());
        again.used = Some(Body::new([0x44; 32], b"other".to_vec()).digest());
        (again, body)
    }

    #[test]
    fn a_statement_sent_again_is_the_same_request_and_other_content_is_not() {
        let first = vector_statement().given;
        let first_body = Body::new([0x11; 32], b"Looks right.".to_vec());
        let request = first.request(std::slice::from_ref(&first_body));
        let (again, body) = sent_again(&first);
        assert_ne!(again.body, first.body);
        assert_eq!(again.request(std::slice::from_ref(&body)), request);

        // The control: what the caller sent, changed, is another request.
        let other_body = Body::new([0x33; 32], b"Looks wrong.".to_vec());
        let mut other = again.clone();
        other.body = Some(other_body.digest());
        assert_ne!(other.request(&[other_body]), request);
        let mut scoped = again.clone();
        scoped.header.who.scope = BTreeSet::from([Text::from("repo:write")]);
        assert_ne!(scoped.request(std::slice::from_ref(&body)), request);
        let mut acted = again.clone();
        acted.header.who.actor = Some(Actor {
            issuer: Text::from("https://bots.example.invalid"),
            subject: Text::from("bot"),
        });
        assert_ne!(acted.request(std::slice::from_ref(&body)), request);
        let mut elsewhere = again;
        elsewhere.change = Count::new(13).unwrap();
        assert_ne!(elsewhere.request(&[body]), request);
    }

    #[test]
    fn a_move_judged_again_is_the_same_request_and_another_ref_is_not() {
        let movement = NewMove {
            header: vector_statement().given.header,
            reference: Text::from("main"),
            before: None,
            after: Some(Commit {
                name: CommitName::Sha1([1; 20]),
                digest: ContentDigest::V1([1; 32]),
            }),
            arrived: BTreeSet::new(),
            left: BTreeSet::new(),
            undoes: None,
            carried_by: None,
            rules: None,
            judge: None,
            filled: BTreeMap::new(),
            generations: BTreeSet::new(),
            edits_read: BTreeSet::new(),
            refs: BTreeSet::new(),
            used: None,
        };
        let mut judged = movement.clone();
        judged.header.at = "2026-01-02T03:04:06.000007Z".parse().unwrap();
        judged.carried_by = Some(Who::principal(principal()));
        judged.rules = Some(Count::new(4).unwrap());
        judged.judge = Some(Count::ONE);
        judged.generations = BTreeSet::from([ChangeGeneration {
            change: Count::ONE,
            generation: Count::new(2).unwrap(),
        }]);
        judged.refs = BTreeSet::from([RefPosition {
            reference: Text::from("rules"),
            position: Count::new(4).unwrap(),
        }]);
        assert_eq!(judged.request(&[]), movement.request(&[]));
        let mut other = judged;
        other.reference = Text::from("release");
        assert_ne!(other.request(&[]), movement.request(&[]));
    }

    fn at(change: u64, version: u64) -> VersionRef {
        VersionRef {
            change: Count::new(change).unwrap(),
            version: Count::new(version).unwrap(),
        }
    }

    fn reference(name: &[u8], position: u64) -> RefPosition {
        RefPosition {
            reference: Text::new(name.to_vec()),
            position: Count::new(position).unwrap(),
        }
    }

    /// The move of ADR 0121's vector, its lists given shuffled and with an element twice, or
    /// already in order.
    fn vector_move(shuffled: bool) -> MoveRecord {
        let digest = |byte: u8| RecordDigest::from_bytes([byte; 32]);
        let edits = |byte: u8| EditsDigest::from_bytes([byte; 32]);
        let generation = |change: u64, generation: u64| ChangeGeneration {
            change: Count::new(change).unwrap(),
            generation: Count::new(generation).unwrap(),
        };
        let read = |byte: u8, count: u64| EditsRead {
            edits: edits(byte),
            count: Count::new(count).unwrap(),
        };
        let mut header = vector_statement().given.header;
        let (arrived, scope, filled, generations, edits_read, refs) = if shuffled {
            (
                vec![at(10, 1), at(9, 2), at(10, 1), at(9, 1)],
                vec!["repo:write", "repo:read", "repo:write"],
                vec![
                    ("review", vec![digest(2), digest(1), digest(2)]),
                    ("check", vec![digest(3)]),
                ],
                vec![generation(10, 5), generation(9, 30), generation(9, 4)],
                vec![read(0xbb, 1), read(0xaa, 4)],
                vec![
                    reference(b"rules", 10),
                    reference(b"last-\xffgreen", 7),
                    reference(b"rules", 9),
                    reference(b"rules", 10),
                ],
            )
        } else {
            (
                vec![at(9, 1), at(9, 2), at(10, 1)],
                vec!["repo:read", "repo:write"],
                vec![
                    ("check", vec![digest(3)]),
                    ("review", vec![digest(1), digest(2)]),
                ],
                vec![generation(9, 4), generation(9, 30), generation(10, 5)],
                vec![read(0xaa, 4), read(0xbb, 1)],
                vec![
                    reference(b"last-\xffgreen", 7),
                    reference(b"rules", 9),
                    reference(b"rules", 10),
                ],
            )
        };
        header.who.scope = scope.into_iter().map(Text::from).collect();
        MoveRecord {
            term: Count::ONE,
            position: Count::new(3).unwrap(),
            previous: Some(digest(0x44)),
            given: NewMove {
                header,
                reference: Text::from("main"),
                before: None,
                after: Some(Commit {
                    name: CommitName::Sha1([1; 20]),
                    digest: ContentDigest::V1([1; 32]),
                }),
                arrived: arrived.into_iter().collect(),
                left: BTreeSet::from([at(3, 1)]),
                undoes: None,
                carried_by: None,
                rules: None,
                judge: None,
                filled: filled
                    .into_iter()
                    .map(|(requirement, statements)| {
                        (Text::from(requirement), statements.into_iter().collect())
                    })
                    .collect(),
                generations: generations.into_iter().collect(),
                edits_read: edits_read.into_iter().collect(),
                refs: refs.into_iter().collect(),
                used: None,
            },
        }
    }

    #[test]
    fn gives_the_move_test_vector_of_adr_0121_whatever_order_its_lists_came_in() {
        // Numbers by their size, so 9 before 10; text by its bytes, so the ref with the byte FF
        // before `rules`, and `check` before `review`; each element once.
        let expected = concat!(
            "{\"after\":{\"digest\":\"digest-v1:0101010101010101010101010101010101010101010101010101010101010101\",\"name\":\"git-sha1:0101010101010101010101010101010101010101\"},",
            "\"arrived\":[{\"change\":9,\"version\":1},{\"change\":9,\"version\":2},{\"change\":10,\"version\":1}],",
            "\"at\":\"2026-01-02T03:04:05.000007Z\",",
            "\"edits_read\":[{\"count\":4,\"edits\":\"edits-v1:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"},{\"count\":1,\"edits\":\"edits-v1:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\"}],",
            "\"filled\":[{\"requirement\":\"check\",\"statements\":[\"record-v1:0303030303030303030303030303030303030303030303030303030303030303\"]},{\"requirement\":\"review\",\"statements\":[\"record-v1:0101010101010101010101010101010101010101010101010101010101010101\",\"record-v1:0202020202020202020202020202020202020202020202020202020202020202\"]}],",
            "\"form\":1,",
            "\"generations\":[{\"change\":9,\"generation\":4},{\"change\":9,\"generation\":30},{\"change\":10,\"generation\":5}],",
            "\"left\":[{\"change\":3,\"version\":1}],",
            "\"position\":3,",
            "\"previous\":\"record-v1:4444444444444444444444444444444444444444444444444444444444444444\",",
            "\"record\":\"move\",\"ref\":\"main\",",
            "\"refs\":[{\"position\":7,\"ref\":\"last-\u{fffd}green\",\"ref_base64\":\"bGFzdC3/Z3JlZW4=\"},{\"position\":9,\"ref\":\"rules\"},{\"position\":10,\"ref\":\"rules\"}],",
            "\"repository\":7,\"term\":1,",
            "\"who\":{\"principal\":\"01890a5d-ac96-774b-bcce-b302099a8057\",\"proof\":{\"for_this\":false,\"issuer\":\"https://id.example.invalid\",\"method\":\"bearer\",\"verified_at\":\"2026-01-02T03:04:05.000006Z\"},\"scope\":[\"repo:read\",\"repo:write\"]}}"
        );
        let shuffled = vector_move(true);
        assert_eq!(
            String::from_utf8(shuffled.value().canonical()).unwrap(),
            expected
        );
        assert_eq!(shuffled, vector_move(false));
        assert_eq!(
            shuffled.digest().to_string(),
            "record-v1:09b3fcbbec7d91a021a090ab6b7c82ff26670ad8593955742c641a97f8b731e6"
        );
    }

    #[test]
    fn a_sessions_lists_are_in_order_of_their_ids_and_names() {
        let server = || Spelled::Known(VouchedBy::Server);
        let id = |last: &str| -> Id {
            format!("01890a5d-ac96-774b-bcce-b302099a80{last}")
                .parse()
                .unwrap()
        };
        let commit = |name: CommitName, byte: u8| Commit {
            name,
            digest: ContentDigest::V1([byte; 32]),
        };
        let record = SessionRecord {
            term: Count::ONE,
            given: NewSession {
                header: Header {
                    who: Who::principal(principal()),
                    ..vector_statement().given.header
                },
                id: id("60"),
                asked_by: None,
                steered_by: Some(Vouched {
                    value: BTreeSet::from([id("5b"), id("0a"), id("5b")]),
                    vouched_by: server(),
                }),
                parent: None,
                model: None,
                model_version: None,
                tool: None,
                tool_version: None,
                sources: Some(Vouched {
                    // `git-sha1:` is before `git-sha256:`, and one name before itself with a
                    // greater digest.
                    value: BTreeSet::from([
                        commit(CommitName::Sha256([0; 32]), 1),
                        commit(CommitName::Sha1([2; 20]), 1),
                        commit(CommitName::Sha1([2; 20]), 0),
                    ]),
                    vouched_by: server(),
                }),
            },
        };
        assert_eq!(
            String::from_utf8(record.value().canonical()).unwrap(),
            concat!(
                "{\"at\":\"2026-01-02T03:04:05.000007Z\",\"form\":1,\"id\":\"01890a5d-ac96-774b-bcce-b302099a8060\",\"record\":\"session\",\"repository\":7,",
                "\"sources\":{\"value\":[",
                "{\"digest\":\"digest-v1:0000000000000000000000000000000000000000000000000000000000000000\",\"name\":\"git-sha1:0202020202020202020202020202020202020202\"},",
                "{\"digest\":\"digest-v1:0101010101010101010101010101010101010101010101010101010101010101\",\"name\":\"git-sha1:0202020202020202020202020202020202020202\"},",
                "{\"digest\":\"digest-v1:0101010101010101010101010101010101010101010101010101010101010101\",\"name\":\"git-sha256:0000000000000000000000000000000000000000000000000000000000000000\"}",
                "],\"vouched_by\":\"server\"},",
                "\"steered_by\":{\"value\":[\"01890a5d-ac96-774b-bcce-b302099a800a\",\"01890a5d-ac96-774b-bcce-b302099a805b\"],\"vouched_by\":\"server\"},",
                "\"term\":1,\"who\":{\"principal\":\"01890a5d-ac96-774b-bcce-b302099a8057\"}}"
            )
        );
    }

    #[test]
    fn each_list_is_spelled_as_adr_0121_spells_it() {
        fn words<L: List>() -> Vec<&'static str> {
            L::ALL.iter().map(|word| word.as_str()).collect()
        }
        assert_eq!(
            words::<How>(),
            [
                "sealed", "carried", "merged", "by_hand", "imported", "revert"
            ]
        );
        assert_eq!(words::<VouchedBy>(), ["server", "machine", "agent"]);
        assert_eq!(words::<Cause>(), ["timeline", "command"]);
        assert_eq!(words::<crate::domain::who::Method>(), ["bearer"]);
        assert_eq!(
            words::<Conclusion>(),
            [
                "yes",
                "passed",
                "failed",
                "timed_out",
                "cancelled",
                "could_not_run"
            ]
        );
        for word in words::<Conclusion>() {
            assert!(matches!(
                word.parse::<Spelled<Conclusion>>(),
                Ok(Spelled::Known(known)) if known.as_str() == word
            ));
        }
    }

    #[test]
    fn a_conclusion_is_one_its_kind_takes() {
        let with = |kind: Kind, conclusion: &str| {
            let mut statement = vector_statement().given;
            statement.kind = kind;
            statement.content.conclusion = Some(conclusion.parse().unwrap());
            statement.spelled()
        };
        assert_eq!(with(Kind::Approve, "yes"), Ok(()));
        assert_eq!(
            with(Kind::Approve, "passed"),
            Err(Unlisted::new("conclusion", "passed"))
        );
        for passed in [
            "passed",
            "failed",
            "timed_out",
            "cancelled",
            "could_not_run",
        ] {
            assert_eq!(with(Kind::Check, passed), Ok(()), "{passed}");
        }
        assert_eq!(
            with(Kind::Check, "yes"),
            Err(Unlisted::new("conclusion", "yes"))
        );
        assert_eq!(
            with(Kind::Check, "not_run"),
            Err(Unlisted::new("conclusion", "not_run"))
        );
        for kind in [
            Kind::Request,
            Kind::Withdraw,
            Kind::Revert,
            Kind::Share,
            Kind::Close,
            Kind::Relate,
            Kind::Other("label".parse().unwrap()),
        ] {
            for word in Conclusion::ALL.iter().map(|known| known.as_str()) {
                assert_eq!(
                    with(kind.clone(), word),
                    Err(Unlisted::new("conclusion", word)),
                    "{kind} {word}"
                );
            }
            let mut statement = vector_statement().given;
            statement.kind = kind.clone();
            statement.content.conclusion = None;
            assert_eq!(statement.spelled(), Ok(()), "{kind}");
        }
    }

    #[test]
    fn an_approval_or_a_check_without_a_conclusion_is_refused() {
        for kind in [Kind::Approve, Kind::Check] {
            let mut statement = vector_statement().given;
            statement.kind = kind.clone();
            statement.content.conclusion = None;
            assert_eq!(
                statement.spelled(),
                Err(Unlisted::missing("conclusion")),
                "{kind}"
            );
        }
    }

    #[test]
    fn a_word_this_build_does_not_know_is_kept_in_the_records_bytes_and_refused_when_written() {
        let mut record = vector_statement();
        if let Some(proof) = &mut record.given.header.who.proof {
            proof.method = "dpop".parse().unwrap();
        }
        assert!(
            String::from_utf8(record.value().canonical())
                .unwrap()
                .contains("\"method\":\"dpop\"")
        );
        assert_eq!(record.given.spelled(), Err(Unlisted::new("method", "dpop")));
        let takeover = NewTakeover {
            cause: "restore".parse().unwrap(),
            ..NewTakeover::timeline(record.given.header.at)
        };
        assert_eq!(takeover.spelled(), Err(Unlisted::new("cause", "restore")));
        assert_eq!(
            NewTakeover::timeline(record.given.header.at).spelled(),
            Ok(())
        );
    }
}
