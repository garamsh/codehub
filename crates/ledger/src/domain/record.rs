//! The records of the ledger and their digests (ADR 0115, "The form of a record").
//!
//! Each record is what its writer gave (`New…`) and what the ledger filled in when it recorded
//! it: the term, and a number, a generation or a position. Its digest is taken over its fields as
//! a JSON object in the bytes of RFC 8785.

use std::fmt;

use super::body::Body;
use super::canonical::{Object, Value};
use super::digest::{BodyDigest, CommitName, ContentDigest, EditsDigest, RecordDigest, sha256};
use super::field::{Bytes, Count, Id, Text, Time, Word};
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

/// A version of a change, by the change's number and the version's.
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

/// A commit, by its name and its folder's digest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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

impl Record for ChangeRecord {
    fn value(&self) -> Value {
        let mut object = header("change", self.term, &self.given.header);
        object.set("change", self.change.value());
        object.set("owner", self.given.owner.value());
        Value::Object(object)
    }
}

/// How a version was made, and with what.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Made {
    /// How: sealed from a workspace, carried without or with a merge, settled by hand, imported,
    /// or a revert. Its words are not yet spelled (issue #506).
    pub how: Word,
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

/// What a statement says: a conclusion. A kind's own fields join it when the kind is built.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Content {
    /// The conclusion. Its words are not yet spelled beyond ADR 0115's `yes` (issue #506).
    pub conclusion: Option<Word>,
}

impl Content {
    fn value(&self) -> Option<Value> {
        let mut object = Object::new();
        object.set_some("conclusion", self.conclusion.as_ref().map(Word::value));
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

/// A session field's value and who vouches for it: the server saw it, the machine running the
/// agent stated it, or the agent said it of itself. Those words are not yet spelled (issue #506).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vouched<T> {
    /// The value.
    pub value: T,
    /// Who vouches for it.
    pub vouched_by: Word,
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
    /// Who may steer it.
    pub steered_by: Option<Vouched<Vec<Id>>>,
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
    pub sources: Option<Vouched<Vec<Commit>>>,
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

/// A ref at a position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefPosition {
    /// The ref.
    pub reference: Text,
    /// Its position.
    pub position: Count,
}

impl RefPosition {
    fn value(&self) -> Value {
        let mut object = Object::new();
        self.reference.set_in(&mut object, "ref");
        object.set("position", self.position.value());
        Value::Object(object)
    }
}

/// The statements that filled a requirement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filled {
    /// The requirement.
    pub requirement: Text,
    /// The statements, by their digests.
    pub statements: Vec<RecordDigest>,
}

/// The generation of a change a move read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChangeGeneration {
    /// The change.
    pub change: Count,
    /// Its generation.
    pub generation: Count,
}

/// The count of an edits row a move read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    pub arrived: Vec<VersionRef>,
    /// Those that leave, where the ref goes back.
    pub left: Vec<VersionRef>,
    /// The landing it undoes, where it is a revert.
    pub undoes: Option<RefPosition>,
    /// What carried it out.
    pub carried_by: Option<Who>,
    /// The position of the rules it was judged by.
    pub rules: Option<Count>,
    /// The version of the judge's meaning.
    pub judge: Option<Count>,
    /// The statements that filled each requirement.
    pub filled: Vec<Filled>,
    /// The generation of each change it read.
    pub generations: Vec<ChangeGeneration>,
    /// The count of each edits row it read.
    pub edits_read: Vec<EditsRead>,
    /// The position of each other ref it read.
    pub refs: Vec<RefPosition>,
    /// The permissions it used, a body by digest.
    pub used: Option<BodyDigest>,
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
                .map(|filled| {
                    let mut inner = Object::new();
                    filled.requirement.set_in(&mut inner, "requirement");
                    inner.set_list(
                        "statements",
                        filled.statements.iter().map(RecordDigest::value).collect(),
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

/// Another server took over, a database was restored, or the operator raised the term.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewTakeover {
    /// When.
    pub at: Time,
    /// Who raised it, where someone did.
    pub who: Option<Who>,
    /// Why.
    pub cause: Word,
}

impl NewTakeover {
    /// The takeover the ledger records by itself where the database's timeline is not the one
    /// its term was taken in. The word is not yet decided (issue #506).
    #[must_use]
    pub fn timeline(at: Time) -> Self {
        Self {
            at,
            who: None,
            cause: Word::known("timeline"),
        }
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
        scoped.header.who.scope = vec![Text::from("repo:write")];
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
                digest: ContentDigest::from_bytes([1; 32]),
            }),
            arrived: Vec::new(),
            left: Vec::new(),
            undoes: None,
            carried_by: None,
            rules: None,
            judge: None,
            filled: Vec::new(),
            generations: Vec::new(),
            edits_read: Vec::new(),
            refs: Vec::new(),
            used: None,
        };
        let mut judged = movement.clone();
        judged.header.at = "2026-01-02T03:04:06.000007Z".parse().unwrap();
        judged.carried_by = Some(Who::principal(principal()));
        judged.rules = Some(Count::new(4).unwrap());
        judged.judge = Some(Count::ONE);
        judged.generations = vec![ChangeGeneration {
            change: Count::ONE,
            generation: Count::new(2).unwrap(),
        }];
        judged.refs = vec![RefPosition {
            reference: Text::from("rules"),
            position: Count::new(4).unwrap(),
        }];
        assert_eq!(judged.request(&[]), movement.request(&[]));
        let mut other = judged;
        other.reference = Text::from("release");
        assert_ne!(other.request(&[]), movement.request(&[]));
    }
}
