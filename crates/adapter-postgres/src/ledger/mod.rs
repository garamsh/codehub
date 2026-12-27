//! The ledger's adapters: the records of the `ledger` crate in the schema `ledger` (ADR 0114,
//! ADR 0115), migration `0045_ledger.sql`, and, in the modules declared below, the changeset log
//! and the release refs that `app` keeps in the schema `public` until #497.
//!
//! Every write is one transaction under READ COMMITTED that first takes the term's advisory lock
//! shared, in a statement of its own, then compares the database's timeline with the one the term
//! was taken in, then takes its attempt id by its unique key, and only then reads and writes. A
//! takeover takes the term's lock exclusive.

pub(crate) mod changeset_log;
pub(crate) mod landings;
pub(crate) mod release_refs;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::str::FromStr;
use std::sync::LazyLock;

use ledger::domain::body::{Body, named_exactly, says_whose};
use ledger::domain::digest::{BodyDigest, EditsDigest, RecordDigest};
use ledger::domain::field::{Bytes, Count, Id, Spelled, Text, Time, Word};
use ledger::domain::lock::LockKey;
use ledger::domain::record::{
    About, ChangeGeneration, ChangeRecord, Commit, Content, EditsRead, FORM, Header, Kind, Made,
    MoveRecord, NewChange, NewMove, NewRemoval, NewSession, NewStatement, NewTakeover, NewVersion,
    Reason, Recorded, RefPosition, RemovalRecord, Request, SessionRecord, StatementRecord,
    TakeoverRecord, VersionRecord, VersionRef, Vouched,
};
use ledger::domain::who::{Actor, Proof, Who};
use ledger::port::driven::ledger::{
    Attempt, BodyState, ChangeHistory, EditsRow, Ledger, LedgerError,
};
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, PgConnection, PgPool, Postgres, Row, Transaction};

use crate::database::Database;
use crate::statements::{Statement, Statements};

/// The statements that filled each requirement of a move.
type Filled = BTreeMap<Text, BTreeSet<RecordDigest>>;

/// The ledger's records in PostgreSQL.
pub struct PostgresLedger {
    pool: PgPool,
    statements: Statements,
}

impl PostgresLedger {
    /// The ledger over `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }
}

fn backend(error: impl Display) -> LedgerError {
    LedgerError::Backend(error.to_string())
}

fn exhausted<T>(_: T) -> LedgerError {
    LedgerError::Exhausted
}

fn unparsed(column: &str, error: impl Display) -> LedgerError {
    LedgerError::Backend(format!(
        "the ledger's column {column} does not parse: {error}"
    ))
}

/// The columns of who, under `prefix`.
fn who_columns(prefix: &str) -> String {
    [
        "principal",
        "actor_issuer",
        "actor_subject",
        "session",
        "proof_method",
        "proof_issuer",
        "proof_verified_at",
        "proof_signed_in_at",
        "proof_for_this",
        "scope",
    ]
    .map(|column| format!("{prefix}_{column}"))
    .join(", ")
}

/// The placeholders of who from `$start`, in the order of [`who_columns`].
fn who_values(start: usize) -> String {
    let n = |offset: usize| start + offset;
    format!(
        "${}::uuid, ${}, ${}, ${}::uuid, ${}, ${}, ledger.from_micros(${}), \
         ledger.from_micros(${}), ${}, ${}",
        n(0),
        n(1),
        n(2),
        n(3),
        n(4),
        n(5),
        n(6),
        n(7),
        n(8),
        n(9)
    )
}

/// How who under `prefix` is selected, each column under its own name.
fn who_select(prefix: &str) -> String {
    format!(
        "{prefix}_principal::text as {prefix}_principal, {prefix}_actor_issuer, \
         {prefix}_actor_subject, {prefix}_session::text as {prefix}_session, \
         {prefix}_proof_method, {prefix}_proof_issuer, \
         ledger.micros({prefix}_proof_verified_at) as {prefix}_proof_verified_at, \
         ledger.micros({prefix}_proof_signed_in_at) as {prefix}_proof_signed_in_at, \
         {prefix}_proof_for_this, {prefix}_scope"
    )
}

/// Binds who, or ten empty values, in the order of [`who_columns`].
fn bind_who<'q>(query: Statement<'q>, who: Option<&Who>) -> Statement<'q> {
    let actor = who.and_then(|who| who.actor.as_ref());
    let proof = who.and_then(|who| who.proof.as_ref());
    query
        .bind(who.map(|who| who.principal.to_string()))
        .bind(actor.map(|actor| actor.issuer.as_bytes().to_vec()))
        .bind(actor.map(|actor| actor.subject.as_bytes().to_vec()))
        .bind(who.and_then(|who| who.session).map(|id| id.to_string()))
        .bind(proof.map(|proof| proof.method.to_string()))
        .bind(proof.map(|proof| proof.issuer.as_bytes().to_vec()))
        .bind(proof.map(|proof| proof.verified_at.unix_micros()))
        .bind(
            proof
                .and_then(|proof| proof.signed_in_at)
                .map(Time::unix_micros),
        )
        .bind(proof.map(|proof| proof.for_this))
        .bind(who.map(|who| {
            who.scope
                .iter()
                .map(|scope| scope.as_bytes().to_vec())
                .collect::<Vec<_>>()
        }))
}

fn get<'r, T>(row: &'r PgRow, column: &str) -> Result<T, LedgerError>
where
    T: sqlx::Decode<'r, Postgres> + sqlx::Type<Postgres>,
{
    row.try_get(column).map_err(|error| unparsed(column, error))
}

fn count(row: &PgRow, column: &str) -> Result<Count, LedgerError> {
    Count::try_from(get::<i64>(row, column)?).map_err(|error| unparsed(column, error))
}

fn count_some(row: &PgRow, column: &str) -> Result<Option<Count>, LedgerError> {
    get::<Option<i64>>(row, column)?
        .map(|value| Count::try_from(value).map_err(|error| unparsed(column, error)))
        .transpose()
}

fn parsed<T: FromStr>(row: &PgRow, column: &str) -> Result<Option<T>, LedgerError>
where
    T::Err: Display,
{
    get::<Option<String>>(row, column)?
        .map(|text| text.parse().map_err(|error| unparsed(column, error)))
        .transpose()
}

fn parsed_required<T: FromStr>(row: &PgRow, column: &str) -> Result<T, LedgerError>
where
    T::Err: Display,
{
    parsed(row, column)?.ok_or_else(|| unparsed(column, "it is empty"))
}

fn time_some(row: &PgRow, column: &str) -> Result<Option<Time>, LedgerError> {
    get::<Option<i64>>(row, column)?
        .map(|micros| Time::from_unix_micros(micros).map_err(|error| unparsed(column, error)))
        .transpose()
}

fn time(row: &PgRow, column: &str) -> Result<Time, LedgerError> {
    time_some(row, column)?.ok_or_else(|| unparsed(column, "it is empty"))
}

/// The bytes a text column keeps.
fn text_column(text: Option<&Text>) -> Option<Vec<u8>> {
    text.map(|text| text.as_bytes().to_vec())
}

fn text_some(row: &PgRow, column: &str) -> Result<Option<Text>, LedgerError> {
    Ok(get::<Option<Vec<u8>>>(row, column)?.map(Text::new))
}

fn counts(row: &PgRow, column: &str) -> Result<Vec<Count>, LedgerError> {
    get::<Vec<i64>>(row, column)?
        .into_iter()
        .map(|value| Count::try_from(value).map_err(|error| unparsed(column, error)))
        .collect()
}

fn digest_bytes(column: &str, bytes: Vec<u8>) -> Result<RecordDigest, LedgerError> {
    <[u8; 32]>::try_from(bytes)
        .map(RecordDigest::from_bytes)
        .map_err(|_| unparsed(column, "it is not 32 bytes"))
}

/// The digest kept with the record of `row`, whose fields are read back in the form this build
/// writes: a record of another form is refused rather than read as this one.
fn record_digest(row: &PgRow) -> Result<RecordDigest, LedgerError> {
    if count(row, "form")? != FORM {
        return Err(unparsed("form", "it is not the form this build reads"));
    }
    digest_bytes("record_digest", get(row, "record_digest")?)
}

fn who_some(row: &PgRow, prefix: &str) -> Result<Option<Who>, LedgerError> {
    let column = |name: &str| format!("{prefix}_{name}");
    let Some(principal) = parsed::<Id>(row, &column("principal"))? else {
        return Ok(None);
    };
    let actor = match (
        text_some(row, &column("actor_issuer"))?,
        text_some(row, &column("actor_subject"))?,
    ) {
        (Some(issuer), Some(subject)) => Some(Actor { issuer, subject }),
        _ => None,
    };
    let proof = match parsed::<Spelled<_>>(row, &column("proof_method"))? {
        None => None,
        Some(method) => Some(Proof {
            method,
            issuer: text_some(row, &column("proof_issuer"))?
                .unwrap_or_else(|| Text::new(Vec::new())),
            verified_at: time(row, &column("proof_verified_at"))?,
            signed_in_at: time_some(row, &column("proof_signed_in_at"))?,
            for_this: get::<Option<bool>>(row, &column("proof_for_this"))?.unwrap_or(false),
        }),
    };
    Ok(Some(Who {
        principal,
        actor,
        session: parsed(row, &column("session"))?,
        proof,
        scope: get::<Option<Vec<Vec<u8>>>>(row, &column("scope"))?
            .unwrap_or_default()
            .into_iter()
            .map(Text::new)
            .collect(),
    }))
}

fn header(row: &PgRow) -> Result<Header, LedgerError> {
    Ok(Header {
        repository: count(row, "repository")?,
        at: time(row, "at")?,
        who: who_some(row, "who")?.ok_or_else(|| unparsed("who_principal", "it is empty"))?,
    })
}

/// The columns every record but a takeover selects.
fn select(table: &str, own: &str) -> String {
    format!(
        "select repository, term, ledger.micros(at) as at, {}, {own}, form, record_digest \
         from ledger.{table}",
        who_select("who")
    )
}

static CHANGES: LazyLock<String> =
    LazyLock::new(|| select("changes", "change, owner::text as owner"));
static VERSIONS: LazyLock<String> = LazyLock::new(|| {
    select(
        "versions",
        "change, version, generation, name, digest, edits, first_change, first_version, \
         made_how, made_tool, made_tool_version, from_change, from_version",
    )
});
static STATEMENTS: LazyLock<String> = LazyLock::new(|| {
    select(
        "statements",
        "id::text as id, change, generation, about_version, about_name, about_digest, \
         about_change, about_id::text as about_id, kind, content_conclusion, \
         content_check, content_path, content_definition, content_key, content_report, \
         replaces::text as replaces, body, used, signature, timestamp",
    )
});
static SESSIONS: LazyLock<String> = LazyLock::new(|| {
    select(
        "sessions",
        "id::text as id, asked_by::text as asked_by, asked_by_vouched_by, \
         steered_by::text[] as steered_by, steered_by_vouched_by, parent::text as parent, \
         parent_vouched_by, model, model_vouched_by, model_version, model_version_vouched_by, \
         tool, tool_vouched_by, tool_version, tool_version_vouched_by, sources_names, \
         sources_digests, sources_vouched_by",
    )
});
static MOVES: LazyLock<String> = LazyLock::new(|| {
    select(
        "moves",
        &format!(
            "ref, position, before_name, before_digest, after_name, after_digest, previous, \
             arrived_changes, arrived_versions, left_changes, left_versions, undoes_ref, \
             undoes_position, {}, rules_position, judge, generations_changes, \
             generations_generations, edits_read_edits, edits_read_counts, refs_refs, \
             refs_positions, used",
            who_select("carried_by")
        ),
    )
});
static REMOVALS: LazyLock<String> = LazyLock::new(|| select("removals", "of, reason"));
static TAKEOVERS: LazyLock<String> = LazyLock::new(|| {
    format!(
        "select term, before, cause, ledger.micros(at) as at, {}, form, record_digest \
         from ledger.takeovers",
        who_select("who")
    )
});

/// An insert into `table` of the record's base columns and `own`, with `own_values` placeholders
/// from `$15` on.
fn insert(table: &str, own: &str, own_values: &str) -> String {
    format!(
        "insert into ledger.{table} (repository, term, at, record_digest, form, {}, {own}) \
         values ($1, $2, ledger.from_micros($3), $4, {}, {}, {own_values})",
        who_columns("who"),
        FORM.get(),
        who_values(5)
    )
}

/// Binds the base columns of [`insert`].
fn bind_base<'q>(
    query: Statement<'q>,
    header: &Header,
    term: Count,
    digest: RecordDigest,
) -> Statement<'q> {
    bind_who(
        query
            .bind(i64::from(header.repository))
            .bind(i64::from(term))
            .bind(header.at.unix_micros())
            .bind(digest.bytes().to_vec()),
        Some(&header.who),
    )
}

fn change_from(row: &PgRow) -> Result<Recorded<ChangeRecord>, LedgerError> {
    Ok(Recorded {
        record: ChangeRecord {
            term: count(row, "term")?,
            change: count(row, "change")?,
            given: NewChange {
                header: header(row)?,
                owner: parsed_required(row, "owner")?,
            },
        },
        digest: record_digest(row)?,
    })
}

fn version_ref(
    row: &PgRow,
    change: &str,
    version: &str,
) -> Result<Option<VersionRef>, LedgerError> {
    Ok(
        match (count_some(row, change)?, count_some(row, version)?) {
            (Some(change), Some(version)) => Some(VersionRef { change, version }),
            _ => None,
        },
    )
}

fn version_from(row: &PgRow) -> Result<Recorded<VersionRecord>, LedgerError> {
    Ok(Recorded {
        record: VersionRecord {
            term: count(row, "term")?,
            generation: count(row, "generation")?,
            version: count(row, "version")?,
            first: version_ref(row, "first_change", "first_version")?,
            given: NewVersion {
                header: header(row)?,
                change: count(row, "change")?,
                name: parsed_required(row, "name")?,
                digest: parsed_required(row, "digest")?,
                edits: parsed(row, "edits")?,
                made: Made {
                    how: parsed_required(row, "made_how")?,
                    tool: text_some(row, "made_tool")?,
                    tool_version: text_some(row, "made_tool_version")?,
                },
                from: version_ref(row, "from_change", "from_version")?,
            },
        },
        digest: record_digest(row)?,
    })
}

fn statement_from(row: &PgRow) -> Result<Recorded<StatementRecord>, LedgerError> {
    let about = match (
        count_some(row, "about_version")?,
        count_some(row, "about_change")?,
        parsed::<Id>(row, "about_id")?,
    ) {
        (Some(version), None, None) => About::Version {
            version,
            commit: Commit {
                name: parsed_required(row, "about_name")?,
                digest: parsed_required(row, "about_digest")?,
            },
        },
        (None, Some(change), None) => About::Change(change),
        (None, None, Some(id)) => About::Statement(id),
        _ => return Err(unparsed("about_version", "it names no one target")),
    };
    Ok(Recorded {
        record: StatementRecord {
            term: count(row, "term")?,
            generation: count(row, "generation")?,
            given: NewStatement {
                header: header(row)?,
                id: parsed_required(row, "id")?,
                change: count(row, "change")?,
                about,
                kind: Kind::from(parsed_required::<Word>(row, "kind")?),
                content: Content {
                    conclusion: parsed(row, "content_conclusion")?,
                    check: text_some(row, "content_check")?,
                    path: text_some(row, "content_path")?,
                    definition: text_some(row, "content_definition")?,
                    key: text_some(row, "content_key")?,
                    report: text_some(row, "content_report")?,
                },
                replaces: parsed(row, "replaces")?,
                body: parsed(row, "body")?,
                used: parsed(row, "used")?,
                signature: get::<Option<Vec<u8>>>(row, "signature")?.map(Bytes),
                timestamp: get::<Option<Vec<u8>>>(row, "timestamp")?.map(Bytes),
            },
        },
        digest: record_digest(row)?,
    })
}

fn vouched<T>(
    row: &PgRow,
    column: &str,
    value: Option<T>,
) -> Result<Option<Vouched<T>>, LedgerError> {
    let by = format!("{column}_vouched_by");
    Ok(match (value, parsed::<Spelled<_>>(row, &by)?) {
        (Some(value), Some(vouched_by)) => Some(Vouched { value, vouched_by }),
        _ => None,
    })
}

fn session_from(row: &PgRow) -> Result<Recorded<SessionRecord>, LedgerError> {
    let steered = get::<Option<Vec<String>>>(row, "steered_by")?
        .map(|ids| {
            ids.iter()
                .map(|id| id.parse().map_err(|error| unparsed("steered_by", error)))
                .collect::<Result<BTreeSet<Id>, _>>()
        })
        .transpose()?;
    let sources = match (
        get::<Option<Vec<String>>>(row, "sources_names")?,
        get::<Option<Vec<String>>>(row, "sources_digests")?,
    ) {
        (Some(names), Some(digests)) => Some(
            names
                .iter()
                .zip(&digests)
                .map(|(name, digest)| {
                    Ok(Commit {
                        name: name
                            .parse()
                            .map_err(|error| unparsed("sources_names", error))?,
                        digest: digest
                            .parse()
                            .map_err(|error| unparsed("sources_digests", error))?,
                    })
                })
                .collect::<Result<BTreeSet<_>, LedgerError>>()?,
        ),
        _ => None,
    };
    Ok(Recorded {
        record: SessionRecord {
            term: count(row, "term")?,
            given: NewSession {
                header: header(row)?,
                id: parsed_required(row, "id")?,
                asked_by: vouched(row, "asked_by", parsed(row, "asked_by")?)?,
                steered_by: vouched(row, "steered_by", steered)?,
                parent: vouched(row, "parent", parsed(row, "parent")?)?,
                model: vouched(row, "model", text_some(row, "model")?)?,
                model_version: vouched(row, "model_version", text_some(row, "model_version")?)?,
                tool: vouched(row, "tool", text_some(row, "tool")?)?,
                tool_version: vouched(row, "tool_version", text_some(row, "tool_version")?)?,
                sources: vouched(row, "sources", sources)?,
            },
        },
        digest: record_digest(row)?,
    })
}

fn commit(row: &PgRow, name: &str, digest: &str) -> Result<Option<Commit>, LedgerError> {
    Ok(match (parsed(row, name)?, parsed(row, digest)?) {
        (Some(name), Some(digest)) => Some(Commit { name, digest }),
        _ => None,
    })
}

fn version_refs(
    row: &PgRow,
    changes: &str,
    versions: &str,
) -> Result<BTreeSet<VersionRef>, LedgerError> {
    Ok(counts(row, changes)?
        .into_iter()
        .zip(counts(row, versions)?)
        .map(|(change, version)| VersionRef { change, version })
        .collect())
}

/// The landing the move of `row` undoes.
fn undoes(row: &PgRow) -> Result<Option<RefPosition>, LedgerError> {
    Ok(
        match (
            text_some(row, "undoes_ref")?,
            count_some(row, "undoes_position")?,
        ) {
            (Some(reference), Some(position)) => Some(RefPosition {
                reference,
                position,
            }),
            _ => None,
        },
    )
}

fn move_from(row: &PgRow, filled: Filled) -> Result<Recorded<MoveRecord>, LedgerError> {
    let previous = get::<Option<Vec<u8>>>(row, "previous")?
        .map(|bytes| digest_bytes("previous", bytes))
        .transpose()?;
    let edits_read = get::<Vec<String>>(row, "edits_read_edits")?
        .iter()
        .zip(counts(row, "edits_read_counts")?)
        .map(|(edits, count)| {
            Ok(EditsRead {
                edits: edits
                    .parse()
                    .map_err(|error| unparsed("edits_read_edits", error))?,
                count,
            })
        })
        .collect::<Result<BTreeSet<_>, LedgerError>>()?;
    Ok(Recorded {
        record: MoveRecord {
            term: count(row, "term")?,
            position: count(row, "position")?,
            previous,
            given: NewMove {
                header: header(row)?,
                reference: Text::new(get(row, "ref")?),
                before: commit(row, "before_name", "before_digest")?,
                after: commit(row, "after_name", "after_digest")?,
                arrived: version_refs(row, "arrived_changes", "arrived_versions")?,
                left: version_refs(row, "left_changes", "left_versions")?,
                undoes: undoes(row)?,
                carried_by: who_some(row, "carried_by")?,
                rules: count_some(row, "rules_position")?,
                judge: count_some(row, "judge")?,
                filled,
                generations: counts(row, "generations_changes")?
                    .into_iter()
                    .zip(counts(row, "generations_generations")?)
                    .map(|(change, generation)| ChangeGeneration { change, generation })
                    .collect(),
                edits_read,
                refs: get::<Vec<Vec<u8>>>(row, "refs_refs")?
                    .into_iter()
                    .map(Text::new)
                    .zip(counts(row, "refs_positions")?)
                    .map(|(reference, position)| RefPosition {
                        reference,
                        position,
                    })
                    .collect(),
                used: parsed(row, "used")?,
            },
        },
        digest: record_digest(row)?,
    })
}

fn removal_from(row: &PgRow) -> Result<Recorded<RemovalRecord>, LedgerError> {
    let reason: String = get(row, "reason")?;
    Ok(Recorded {
        record: RemovalRecord {
            term: count(row, "term")?,
            given: NewRemoval {
                header: header(row)?,
                of: parsed_required(row, "of")?,
                reason: Reason::from_word(&reason).ok_or_else(|| unparsed("reason", reason))?,
            },
        },
        digest: record_digest(row)?,
    })
}

fn takeover_from(row: &PgRow) -> Result<Recorded<TakeoverRecord>, LedgerError> {
    Ok(Recorded {
        record: TakeoverRecord {
            term: count(row, "term")?,
            before: count(row, "before")?,
            given: NewTakeover {
                at: time(row, "at")?,
                who: who_some(row, "who")?,
                cause: parsed_required(row, "cause")?,
            },
        },
        digest: record_digest(row)?,
    })
}

/// The term and the timeline it was taken in, and the database's timeline now.
async fn timelines(
    statements: Statements,
    connection: &mut PgConnection,
) -> Result<(Option<(i64, i64)>, i64), LedgerError> {
    let (term, held, now): (Option<i64>, Option<i64>, i64) = statements
        .query_as(
            "select t.term, t.timeline, ledger.timeline() \
             from (select 1) as one left join ledger.term as t on true",
        )
        .fetch_one(connection)
        .await
        .map_err(backend)?;
    Ok((term.zip(held), now))
}

async fn lock(
    statements: Statements,
    connection: &mut PgConnection,
    shared: bool,
) -> Result<(), LedgerError> {
    let sql = if shared {
        "select pg_advisory_xact_lock_shared($1, $2)"
    } else {
        "select pg_advisory_xact_lock($1, $2)"
    };
    statements
        .query(sql)
        .bind(LockKey::TERM.kind)
        .bind(LockKey::TERM.number)
        .execute(connection)
        .await
        .map_err(backend)?;
    Ok(())
}

/// The table an attempt's record is kept in.
#[derive(Clone, Copy)]
enum Table {
    Changes,
    Versions,
    Statements,
    Sessions,
    Moves,
}

impl Table {
    const fn name(self) -> &'static str {
        match self {
            Self::Changes => "changes",
            Self::Versions => "versions",
            Self::Statements => "statements",
            Self::Sessions => "sessions",
            Self::Moves => "moves",
        }
    }
}

impl PostgresLedger {
    /// A transaction to write in, with the term's lock taken shared and the term to write; where
    /// the database's timeline is not the one the term was taken in, a takeover first.
    async fn begin(
        &self,
        at: Time,
    ) -> Result<(Transaction<'static, Postgres>, Count), LedgerError> {
        for _ in 0..2 {
            let mut transaction = self.pool.begin().await.map_err(backend)?;
            lock(self.statements, &mut transaction, true).await?;
            let (held, now) = timelines(self.statements, &mut transaction).await?;
            match held {
                Some((term, timeline)) if timeline == now => {
                    return Ok((transaction, Count::try_from(term).map_err(backend)?));
                }
                None => {
                    self.statements
                        .query(
                            "insert into ledger.term (term, timeline) values (1, $1) \
                             on conflict do nothing",
                        )
                        .bind(now)
                        .execute(&mut *transaction)
                        .await
                        .map_err(backend)?;
                    let (held, now) = timelines(self.statements, &mut transaction).await?;
                    if let Some((term, timeline)) = held
                        && timeline == now
                    {
                        return Ok((transaction, Count::try_from(term).map_err(backend)?));
                    }
                }
                Some(_) => {}
            }
            transaction.rollback().await.map_err(backend)?;
            self.take_over(NewTakeover::timeline(at), true).await?;
        }
        Err(LedgerError::Backend(
            "the database's timeline changed again while the term was raised".to_owned(),
        ))
    }

    /// Records a takeover under the term's lock taken exclusive. One the ledger makes by itself
    /// is made only where the timeline still differs, so of two writers that noticed one, one
    /// records it.
    async fn take_over(
        &self,
        given: NewTakeover,
        by_itself: bool,
    ) -> Result<Option<Recorded<TakeoverRecord>>, LedgerError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        lock(self.statements, &mut transaction, false).await?;
        let (held, now) = timelines(self.statements, &mut transaction).await?;
        let before = match held {
            Some((_, timeline)) if by_itself && timeline == now => {
                transaction.commit().await.map_err(backend)?;
                return Ok(None);
            }
            Some((term, _)) => Count::try_from(term).map_err(backend)?,
            None => Count::ONE,
        };
        let record = Recorded::new(TakeoverRecord {
            term: before.next().map_err(exhausted)?,
            before,
            given,
        });
        let sql = format!(
            "insert into ledger.takeovers (term, before, cause, at, record_digest, form, {}) \
             values ($1, $2, $3, ledger.from_micros($4), $5, {}, {})",
            who_columns("who"),
            FORM.get(),
            who_values(6)
        );
        bind_who(
            self.statements
                .query(AssertSqlSafe(sql))
                .bind(i64::from(record.record.term))
                .bind(i64::from(before))
                .bind(record.record.given.cause.to_string())
                .bind(record.record.given.at.unix_micros())
                .bind(record.digest.bytes().to_vec()),
            record.record.given.who.as_ref(),
        )
        .execute(&mut *transaction)
        .await
        .map_err(backend)?;
        self.statements
            .query(
                "insert into ledger.term (term, timeline) values ($1, $2) \
                 on conflict (only_row) do update set term = excluded.term, \
                 timeline = excluded.timeline",
            )
            .bind(i64::from(record.record.term))
            .bind(now)
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        transaction.commit().await.map_err(backend)?;
        Ok(Some(record))
    }

    /// Takes `attempt` by its unique key, waiting for a transaction that holds it. Answers the
    /// digest of the record an earlier one made with the same request.
    async fn claim(
        &self,
        transaction: &mut PgConnection,
        attempt: Option<Attempt>,
        repository: Count,
        request: RecordDigest,
        table: Table,
    ) -> Result<Option<RecordDigest>, LedgerError> {
        let Some(attempt) = attempt else {
            return Ok(None);
        };
        let taken: Option<bool> = self
            .statements
            .query_scalar(
                "insert into ledger.attempts (principal, id, request, repository) \
                 values ($1::uuid, $2::uuid, $3, $4) on conflict do nothing returning true",
            )
            .bind(attempt.principal.to_string())
            .bind(attempt.id.to_string())
            .bind(request.bytes().to_vec())
            .bind(i64::from(repository))
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?;
        if taken.is_some() {
            return Ok(None);
        }
        let (held, record, digest): (Option<Vec<u8>>, Option<String>, Option<Vec<u8>>) = self
            .statements
            .query_as(
                "select request, record, record_digest from ledger.attempts \
                 where principal = $1::uuid and id = $2::uuid",
            )
            .bind(attempt.principal.to_string())
            .bind(attempt.id.to_string())
            .fetch_one(&mut *transaction)
            .await
            .map_err(backend)?;
        match (record, digest) {
            (Some(record), Some(digest))
                if held.as_deref() == Some(&request.bytes()[..]) && record == table.name() =>
            {
                digest_bytes("record_digest", digest).map(Some)
            }
            _ => Err(LedgerError::AttemptReused),
        }
    }

    /// Writes what `attempt` did, in its transaction.
    async fn settle(
        &self,
        transaction: &mut PgConnection,
        attempt: Option<Attempt>,
        table: Table,
        digest: RecordDigest,
    ) -> Result<(), LedgerError> {
        let Some(attempt) = attempt else {
            return Ok(());
        };
        self.statements
            .query(
                "update ledger.attempts set record = $3, record_digest = $4 \
                 where principal = $1::uuid and id = $2::uuid",
            )
            .bind(attempt.principal.to_string())
            .bind(attempt.id.to_string())
            .bind(table.name())
            .bind(digest.bytes().to_vec())
            .execute(transaction)
            .await
            .map_err(backend)?;
        Ok(())
    }

    /// The row of `table` with the record digest `digest`.
    async fn by_digest(
        &self,
        connection: &mut PgConnection,
        select: &str,
        digest: RecordDigest,
    ) -> Result<PgRow, LedgerError> {
        self.statements
            .query(AssertSqlSafe(format!("{select} where record_digest = $1")))
            .bind(digest.bytes().to_vec())
            .fetch_one(connection)
            .await
            .map_err(backend)
    }

    async fn keep_bodies(
        &self,
        transaction: &mut PgConnection,
        repository: Count,
        bodies: &[Body],
    ) -> Result<(), LedgerError> {
        for body in bodies {
            self.statements
                .query(
                    "insert into ledger.bodies (repository, digest, salt, bytes) \
                     values ($1, $2, $3, $4) on conflict do nothing",
                )
                .bind(i64::from(repository))
                .bind(body.digest().to_string())
                .bind(body.salt().to_vec())
                .bind(body.bytes().to_vec())
                .execute(&mut *transaction)
                .await
                .map_err(backend)?;
        }
        Ok(())
    }

    /// The filled requirements of the moves of a ref after `after`, by position.
    async fn filled(
        &self,
        repository: Count,
        reference: &Text,
        after: Count,
    ) -> Result<Vec<(Count, Text, BTreeSet<RecordDigest>)>, LedgerError> {
        let rows: Vec<(i64, Vec<u8>, Vec<Vec<u8>>)> = self
            .statements
            .query_as(
                "select position, requirement, statements from ledger.move_filled \
                 where repository = $1 and ref = $2 and position > $3 \
                 order by position, ordinal",
            )
            .bind(i64::from(repository))
            .bind(reference.as_bytes().to_vec())
            .bind(i64::from(after))
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        rows.into_iter()
            .map(|(position, requirement, statements)| {
                Ok((
                    Count::try_from(position).map_err(backend)?,
                    Text::new(requirement),
                    statements
                        .into_iter()
                        .map(|bytes| digest_bytes("statements", bytes))
                        .collect::<Result<_, _>>()?,
                ))
            })
            .collect()
    }
}

/// The parts of a commit as the columns keep them.
fn commit_columns(commit: Option<&Commit>) -> (Option<String>, Option<String>) {
    commit.map_or((None, None), |commit| {
        (
            Some(commit.name.to_string()),
            Some(commit.digest.to_string()),
        )
    })
}

fn vouched_by<T>(vouched: Option<&Vouched<T>>) -> Option<String> {
    vouched.map(|vouched| vouched.vouched_by.to_string())
}

fn vouched_text(vouched: Option<&Vouched<Text>>) -> Option<Vec<u8>> {
    vouched.map(|vouched| vouched.value.as_bytes().to_vec())
}

#[async_trait::async_trait]
impl Ledger for PostgresLedger {
    async fn open_change(
        &self,
        attempt: Option<Attempt>,
        change: NewChange,
    ) -> Result<Recorded<ChangeRecord>, LedgerError> {
        change.spelled()?;
        let (mut transaction, term) = self.begin(change.header.at).await?;
        if let Some(done) = self
            .claim(
                &mut transaction,
                attempt,
                change.header.repository,
                change.request(&[]),
                Table::Changes,
            )
            .await?
        {
            return change_from(&self.by_digest(&mut transaction, &CHANGES, done).await?);
        }
        let number: i64 = self
            .statements
            .query_scalar("select nextval('ledger.change_numbers')")
            .fetch_one(&mut *transaction)
            .await
            .map_err(backend)?;
        let record = Recorded::new(ChangeRecord {
            term,
            change: Count::try_from(number).map_err(exhausted)?,
            given: change,
        });
        bind_base(
            self.statements.query(AssertSqlSafe(insert(
                "changes",
                "change, owner",
                "$15, $16::uuid",
            ))),
            &record.record.given.header,
            term,
            record.digest,
        )
        .bind(number)
        .bind(record.record.given.owner.to_string())
        .execute(&mut *transaction)
        .await
        .map_err(backend)?;
        self.settle(&mut transaction, attempt, Table::Changes, record.digest)
            .await?;
        transaction.commit().await.map_err(backend)?;
        Ok(record)
    }

    async fn add_version(
        &self,
        attempt: Option<Attempt>,
        version: NewVersion,
    ) -> Result<Recorded<VersionRecord>, LedgerError> {
        version.spelled()?;
        let (mut transaction, term) = self.begin(version.header.at).await?;
        if let Some(done) = self
            .claim(
                &mut transaction,
                attempt,
                version.header.repository,
                version.request(&[]),
                Table::Versions,
            )
            .await?
        {
            return version_from(&self.by_digest(&mut transaction, &VERSIONS, done).await?);
        }
        let repository = i64::from(version.header.repository);
        let change = i64::from(version.change);
        if let Some(from) = version.from {
            let found: Option<i32> = self
                .statements
                .query_scalar(
                    "select 1 from ledger.versions \
                     where repository = $1 and change = $2 and version = $3",
                )
                .bind(repository)
                .bind(i64::from(from.change))
                .bind(i64::from(from.version))
                .fetch_optional(&mut *transaction)
                .await
                .map_err(backend)?;
            if found.is_none() {
                return Err(LedgerError::NoSuchVersion);
            }
        }
        let (generation, versions): (i64, i64) = self
            .statements
            .query_as(
                "select generation, versions from ledger.changes \
                 where repository = $1 and change = $2 for update",
            )
            .bind(repository)
            .bind(change)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?
            .ok_or(LedgerError::NoSuchChange)?;
        let generation = Count::try_from(generation)
            .and_then(Count::next)
            .map_err(exhausted)?;
        let number = Count::try_from(versions)
            .and_then(Count::next)
            .map_err(exhausted)?;
        let first = match version.edits {
            None => None,
            Some(edits) => {
                let (first_change, first_version): (i64, i64) = self
                    .statements
                    .query_as(
                        "insert into ledger.edits as row \
                         (repository, edits, first_change, first_version, count) \
                         values ($1, $2, $3, $4, 1) \
                         on conflict (repository, edits) do update set count = row.count + 1 \
                         returning first_change, first_version",
                    )
                    .bind(repository)
                    .bind(edits.to_string())
                    .bind(change)
                    .bind(i64::from(number))
                    .fetch_one(&mut *transaction)
                    .await
                    .map_err(backend)?;
                Some(VersionRef {
                    change: Count::try_from(first_change).map_err(backend)?,
                    version: Count::try_from(first_version).map_err(backend)?,
                })
            }
        };
        let record = Recorded::new(VersionRecord {
            term,
            generation,
            version: number,
            first,
            given: version,
        });
        let given = &record.record.given;
        bind_base(
            self.statements.query(AssertSqlSafe(insert(
                "versions",
                "change, version, generation, name, digest, edits, first_change, first_version, \
                 made_how, made_tool, made_tool_version, from_change, from_version",
                "$15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27",
            ))),
            &given.header,
            term,
            record.digest,
        )
        .bind(change)
        .bind(i64::from(number))
        .bind(i64::from(generation))
        .bind(given.name.to_string())
        .bind(given.digest.to_string())
        .bind(given.edits.map(|edits| edits.to_string()))
        .bind(first.map(|first| i64::from(first.change)))
        .bind(first.map(|first| i64::from(first.version)))
        .bind(given.made.how.to_string())
        .bind(
            given
                .made
                .tool
                .as_ref()
                .map(|tool| tool.as_bytes().to_vec()),
        )
        .bind(
            given
                .made
                .tool_version
                .as_ref()
                .map(|version| version.as_bytes().to_vec()),
        )
        .bind(given.from.map(|from| i64::from(from.change)))
        .bind(given.from.map(|from| i64::from(from.version)))
        .execute(&mut *transaction)
        .await
        .map_err(backend)?;
        self.statements
            .query(
                "update ledger.changes set generation = $3, versions = $4 \
                 where repository = $1 and change = $2",
            )
            .bind(repository)
            .bind(change)
            .bind(i64::from(generation))
            .bind(i64::from(number))
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        self.settle(&mut transaction, attempt, Table::Versions, record.digest)
            .await?;
        transaction.commit().await.map_err(backend)?;
        Ok(record)
    }

    async fn add_statement(
        &self,
        attempt: Option<Attempt>,
        statement: NewStatement,
        bodies: Vec<Body>,
    ) -> Result<Recorded<StatementRecord>, LedgerError> {
        statement.spelled()?;
        if !named_exactly(&[statement.body, statement.used], &bodies) {
            return Err(LedgerError::Bodies);
        }
        if !says_whose(statement.used, &bodies) {
            return Err(LedgerError::Nobodys);
        }
        let (mut transaction, term) = self.begin(statement.header.at).await?;
        if let Some(done) = self
            .claim(
                &mut transaction,
                attempt,
                statement.header.repository,
                statement.request(&bodies),
                Table::Statements,
            )
            .await?
        {
            return statement_from(&self.by_digest(&mut transaction, &STATEMENTS, done).await?);
        }
        let repository = i64::from(statement.header.repository);
        let change = i64::from(statement.change);
        let generation: i64 = self
            .statements
            .query_scalar(
                "select generation from ledger.changes \
                 where repository = $1 and change = $2 for update",
            )
            .bind(repository)
            .bind(change)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?
            .ok_or(LedgerError::NoSuchChange)?;
        let change_of = async |transaction: &mut PgConnection, id: Id| {
            self.statements
                .query_scalar::<i64>(
                    "select change from ledger.statements where repository = $1 and id = $2::uuid",
                )
                .bind(repository)
                .bind(id.to_string())
                .fetch_optional(transaction)
                .await
                .map_err(backend)
        };
        if change_of(&mut *transaction, statement.id).await?.is_some() {
            return Err(LedgerError::Taken);
        }
        match &statement.about {
            About::Version { version, commit } => {
                let held: Option<(String, String)> = self
                    .statements
                    .query_as(
                        "select name, digest from ledger.versions \
                         where repository = $1 and change = $2 and version = $3",
                    )
                    .bind(repository)
                    .bind(change)
                    .bind(i64::from(*version))
                    .fetch_optional(&mut *transaction)
                    .await
                    .map_err(backend)?;
                if held != Some((commit.name.to_string(), commit.digest.to_string())) {
                    return Err(LedgerError::NoSuchVersion);
                }
            }
            About::Change(other) => {
                let found: Option<i32> = self
                    .statements
                    .query_scalar(
                        "select 1 from ledger.changes where repository = $1 and change = $2",
                    )
                    .bind(repository)
                    .bind(i64::from(*other))
                    .fetch_optional(&mut *transaction)
                    .await
                    .map_err(backend)?;
                if found.is_none() {
                    return Err(LedgerError::NoSuchChange);
                }
            }
            About::Statement(id) => {
                if change_of(&mut *transaction, *id).await? != Some(change) {
                    return Err(LedgerError::NoSuchStatement);
                }
            }
        }
        if let Some(replaced) = statement.replaces
            && change_of(&mut *transaction, replaced).await? != Some(change)
        {
            return Err(LedgerError::NoSuchStatement);
        }
        let generation = Count::try_from(generation)
            .and_then(Count::next)
            .map_err(exhausted)?;
        let record = Recorded::new(StatementRecord {
            term,
            generation,
            given: statement,
        });
        let given = &record.record.given;
        let (about_version, about_name, about_digest, about_change, about_id) = match &given.about {
            About::Version { version, commit } => (
                Some(i64::from(*version)),
                Some(commit.name.to_string()),
                Some(commit.digest.to_string()),
                None,
                None,
            ),
            About::Change(other) => (None, None, None, Some(i64::from(*other)), None),
            About::Statement(id) => (None, None, None, None, Some(id.to_string())),
        };
        bind_base(
            self.statements.query(AssertSqlSafe(insert(
                "statements",
                "id, change, generation, about_version, about_name, about_digest, about_change, \
                 about_id, kind, content_conclusion, replaces, body, used, signature, timestamp, \
                 content_check, content_path, content_definition, content_key, content_report",
                "$15::uuid, $16, $17, $18, $19, $20, $21, $22::uuid, $23, $24, $25::uuid, $26, \
                 $27, $28, $29, $30, $31, $32, $33, $34",
            ))),
            &given.header,
            term,
            record.digest,
        )
        .bind(given.id.to_string())
        .bind(change)
        .bind(i64::from(generation))
        .bind(about_version)
        .bind(about_name)
        .bind(about_digest)
        .bind(about_change)
        .bind(about_id)
        .bind(given.kind.as_str().to_owned())
        .bind(given.content.conclusion.as_ref().map(Spelled::to_string))
        .bind(given.replaces.map(|id| id.to_string()))
        .bind(given.body.map(|body| body.to_string()))
        .bind(given.used.map(|used| used.to_string()))
        .bind(given.signature.as_ref().map(|bytes| bytes.0.clone()))
        .bind(given.timestamp.as_ref().map(|bytes| bytes.0.clone()))
        .bind(text_column(given.content.check.as_ref()))
        .bind(text_column(given.content.path.as_ref()))
        .bind(text_column(given.content.definition.as_ref()))
        .bind(text_column(given.content.key.as_ref()))
        .bind(text_column(given.content.report.as_ref()))
        .execute(&mut *transaction)
        .await
        .map_err(backend)?;
        self.statements
            .query(
                "update ledger.changes set generation = $3 where repository = $1 and change = $2",
            )
            .bind(repository)
            .bind(change)
            .bind(i64::from(generation))
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        self.keep_bodies(
            &mut transaction,
            record.record.given.header.repository,
            &bodies,
        )
        .await?;
        self.settle(&mut transaction, attempt, Table::Statements, record.digest)
            .await?;
        transaction.commit().await.map_err(backend)?;
        Ok(record)
    }

    async fn record_session(
        &self,
        attempt: Option<Attempt>,
        session: NewSession,
    ) -> Result<Recorded<SessionRecord>, LedgerError> {
        session.spelled()?;
        let (mut transaction, term) = self.begin(session.header.at).await?;
        if let Some(done) = self
            .claim(
                &mut transaction,
                attempt,
                session.header.repository,
                session.request(&[]),
                Table::Sessions,
            )
            .await?
        {
            return session_from(&self.by_digest(&mut transaction, &SESSIONS, done).await?);
        }
        let record = Recorded::new(SessionRecord {
            term,
            given: session,
        });
        let given = &record.record.given;
        let inserted = bind_base(
            self.statements.query(AssertSqlSafe(insert(
                "sessions",
                "id, asked_by, asked_by_vouched_by, steered_by, steered_by_vouched_by, parent, \
                 parent_vouched_by, model, model_vouched_by, model_version, \
                 model_version_vouched_by, tool, tool_vouched_by, tool_version, \
                 tool_version_vouched_by, sources_names, sources_digests, sources_vouched_by",
                "$15::uuid, $16::uuid, $17, $18::uuid[], $19, $20::uuid, $21, $22, $23, $24, $25, \
                 $26, $27, $28, $29, $30, $31, $32",
            ))),
            &given.header,
            term,
            record.digest,
        )
        .bind(given.id.to_string())
        .bind(given.asked_by.as_ref().map(|asked| asked.value.to_string()))
        .bind(vouched_by(given.asked_by.as_ref()))
        .bind(
            given
                .steered_by
                .as_ref()
                .map(|steered| steered.value.iter().map(Id::to_string).collect::<Vec<_>>()),
        )
        .bind(vouched_by(given.steered_by.as_ref()))
        .bind(given.parent.as_ref().map(|parent| parent.value.to_string()))
        .bind(vouched_by(given.parent.as_ref()))
        .bind(vouched_text(given.model.as_ref()))
        .bind(vouched_by(given.model.as_ref()))
        .bind(vouched_text(given.model_version.as_ref()))
        .bind(vouched_by(given.model_version.as_ref()))
        .bind(vouched_text(given.tool.as_ref()))
        .bind(vouched_by(given.tool.as_ref()))
        .bind(vouched_text(given.tool_version.as_ref()))
        .bind(vouched_by(given.tool_version.as_ref()))
        .bind(given.sources.as_ref().map(|sources| {
            sources
                .value
                .iter()
                .map(|source| source.name.to_string())
                .collect::<Vec<_>>()
        }))
        .bind(given.sources.as_ref().map(|sources| {
            sources
                .value
                .iter()
                .map(|source| source.digest.to_string())
                .collect::<Vec<_>>()
        }))
        .bind(vouched_by(given.sources.as_ref()))
        .execute(&mut *transaction)
        .await;
        match inserted {
            Ok(_) => {}
            Err(error)
                if error
                    .as_database_error()
                    .is_some_and(|error| error.is_unique_violation()) =>
            {
                return Err(LedgerError::Taken);
            }
            Err(error) => return Err(backend(error)),
        }
        self.settle(&mut transaction, attempt, Table::Sessions, record.digest)
            .await?;
        transaction.commit().await.map_err(backend)?;
        Ok(record)
    }

    async fn record_move(
        &self,
        attempt: Option<Attempt>,
        movement: NewMove,
        bodies: Vec<Body>,
    ) -> Result<Recorded<MoveRecord>, LedgerError> {
        movement.spelled()?;
        if !named_exactly(&[movement.used], &bodies) {
            return Err(LedgerError::Bodies);
        }
        if !says_whose(movement.used, &bodies) {
            return Err(LedgerError::Nobodys);
        }
        let (mut transaction, term) = self.begin(movement.header.at).await?;
        if let Some(done) = self
            .claim(
                &mut transaction,
                attempt,
                movement.header.repository,
                movement.request(&bodies),
                Table::Moves,
            )
            .await?
        {
            let row = self.by_digest(&mut transaction, &MOVES, done).await?;
            let position = count(&row, "position")?;
            let before = Count::new(position.get() - 1).map_err(backend)?;
            let filled = self
                .filled(movement.header.repository, &movement.reference, before)
                .await?
                .into_iter()
                .filter(|(at, _, _)| *at == position)
                .map(|(_, requirement, statements)| (requirement, statements))
                .collect();
            return move_from(&row, filled);
        }
        let repository = i64::from(movement.header.repository);
        let reference = movement.reference.as_bytes().to_vec();
        let pointer: Option<(i64, Option<String>, Option<String>, Vec<u8>)> = self
            .statements
            .query_as(
                "select position, name, digest, last_move from ledger.refs \
                 where repository = $1 and ref = $2 for update",
            )
            .bind(repository)
            .bind(reference.clone())
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?;
        let parse_commit =
            |name: Option<String>, digest: Option<String>| -> Result<Option<Commit>, LedgerError> {
                Ok(match (name, digest) {
                    (Some(name), Some(digest)) => Some(Commit {
                        name: name.parse().map_err(|error| unparsed("name", error))?,
                        digest: digest.parse().map_err(|error| unparsed("digest", error))?,
                    }),
                    _ => None,
                })
            };
        let (position, previous, made) = match pointer {
            Some((position, name, digest, last)) => {
                let current = parse_commit(name, digest)?;
                if current != movement.before {
                    return Err(LedgerError::Moved { current });
                }
                (
                    Count::try_from(position)
                        .and_then(Count::next)
                        .map_err(exhausted)?,
                    Some(digest_bytes("last_move", last)?),
                    false,
                )
            }
            None if movement.before.is_none() => (Count::ONE, None, true),
            None => return Err(LedgerError::Moved { current: None }),
        };
        let record = Recorded::new(MoveRecord {
            term,
            position,
            previous,
            given: movement,
        });
        let given = &record.record.given;
        let (before_name, before_digest) = commit_columns(given.before.as_ref());
        let (after_name, after_digest) = commit_columns(given.after.as_ref());
        let pointed = if made {
            self.statements.query(
                "insert into ledger.refs (repository, ref, position, name, digest, last_move) \
                 values ($1, $2, $3, $4, $5, $6) on conflict do nothing",
            )
        } else {
            self.statements.query(
                "update ledger.refs set position = $3, name = $4, digest = $5, last_move = $6 \
                 where repository = $1 and ref = $2",
            )
        }
        .bind(repository)
        .bind(reference.clone())
        .bind(i64::from(position))
        .bind(after_name.clone())
        .bind(after_digest.clone())
        .bind(record.digest.bytes().to_vec())
        .execute(&mut *transaction)
        .await
        .map_err(backend)?
        .rows_affected();
        if pointed != 1 {
            // Another made the ref meanwhile: the insert waited for it, so no move of this one
            // reaches the position that one took.
            transaction.rollback().await.map_err(backend)?;
            let current: Option<(Option<String>, Option<String>)> = self
                .statements
                .query_as("select name, digest from ledger.refs where repository = $1 and ref = $2")
                .bind(repository)
                .bind(reference)
                .fetch_optional(&self.pool)
                .await
                .map_err(backend)?;
            return Err(LedgerError::Moved {
                current: match current {
                    Some((name, digest)) => parse_commit(name, digest)?,
                    None => None,
                },
            });
        }
        let sql = insert(
            "moves",
            &format!(
                "ref, position, before_name, before_digest, after_name, after_digest, previous, \
                 arrived_changes, arrived_versions, left_changes, left_versions, undoes_ref, \
                 undoes_position, {}, rules_position, judge, generations_changes, \
                 generations_generations, edits_read_edits, edits_read_counts, refs_refs, \
                 refs_positions, used",
                who_columns("carried_by")
            ),
            &format!(
                "$15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27, {}, $38, $39, \
                 $40, $41, $42, $43, $44, $45, $46",
                who_values(28)
            ),
        );
        let changes = |refs: &BTreeSet<VersionRef>| -> Vec<i64> {
            refs.iter().map(|at| i64::from(at.change)).collect()
        };
        let versions = |refs: &BTreeSet<VersionRef>| -> Vec<i64> {
            refs.iter().map(|at| i64::from(at.version)).collect()
        };
        let query = bind_base(
            self.statements.query(AssertSqlSafe(sql)),
            &given.header,
            term,
            record.digest,
        )
        .bind(reference.clone())
        .bind(i64::from(position))
        .bind(before_name)
        .bind(before_digest)
        .bind(after_name)
        .bind(after_digest)
        .bind(previous.map(|previous| previous.bytes().to_vec()))
        .bind(changes(&given.arrived))
        .bind(versions(&given.arrived))
        .bind(changes(&given.left))
        .bind(versions(&given.left))
        .bind(
            given
                .undoes
                .as_ref()
                .map(|undoes| undoes.reference.as_bytes().to_vec()),
        )
        .bind(
            given
                .undoes
                .as_ref()
                .map(|undoes| i64::from(undoes.position)),
        );
        bind_who(query, given.carried_by.as_ref())
            .bind(given.rules.map(i64::from))
            .bind(given.judge.map(i64::from))
            .bind(
                given
                    .generations
                    .iter()
                    .map(|read| i64::from(read.change))
                    .collect::<Vec<_>>(),
            )
            .bind(
                given
                    .generations
                    .iter()
                    .map(|read| i64::from(read.generation))
                    .collect::<Vec<_>>(),
            )
            .bind(
                given
                    .edits_read
                    .iter()
                    .map(|read| read.edits.to_string())
                    .collect::<Vec<_>>(),
            )
            .bind(
                given
                    .edits_read
                    .iter()
                    .map(|read| i64::from(read.count))
                    .collect::<Vec<_>>(),
            )
            .bind(
                given
                    .refs
                    .iter()
                    .map(|read| read.reference.as_bytes().to_vec())
                    .collect::<Vec<_>>(),
            )
            .bind(
                given
                    .refs
                    .iter()
                    .map(|read| i64::from(read.position))
                    .collect::<Vec<_>>(),
            )
            .bind(given.used.map(|used| used.to_string()))
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        for (ordinal, (requirement, statements)) in given.filled.iter().enumerate() {
            self.statements
                .query(
                    "insert into ledger.move_filled \
                     (repository, ref, position, ordinal, requirement, statements) \
                     values ($1, $2, $3, $4, $5, $6)",
                )
                .bind(repository)
                .bind(reference.clone())
                .bind(i64::from(position))
                .bind(i32::try_from(ordinal).map_err(backend)?)
                .bind(requirement.as_bytes().to_vec())
                .bind(
                    statements
                        .iter()
                        .map(|digest| digest.bytes().to_vec())
                        .collect::<Vec<_>>(),
                )
                .execute(&mut *transaction)
                .await
                .map_err(backend)?;
        }
        self.keep_bodies(
            &mut transaction,
            record.record.given.header.repository,
            &bodies,
        )
        .await?;
        self.settle(&mut transaction, attempt, Table::Moves, record.digest)
            .await?;
        transaction.commit().await.map_err(backend)?;
        Ok(record)
    }

    async fn remove_body(
        &self,
        removal: NewRemoval,
    ) -> Result<Recorded<RemovalRecord>, LedgerError> {
        removal.spelled()?;
        let (mut transaction, term) = self.begin(removal.header.at).await?;
        let kept: Option<bool> = self
            .statements
            .query_scalar(
                "select bytes is not null from ledger.bodies \
                 where repository = $1 and digest = $2 for update",
            )
            .bind(i64::from(removal.header.repository))
            .bind(removal.of.to_string())
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?;
        if kept != Some(true) {
            return Err(LedgerError::NoSuchBody);
        }
        let record = Recorded::new(RemovalRecord {
            term,
            given: removal,
        });
        let given = &record.record.given;
        self.statements
            .query(
                "update ledger.bodies set salt = null, bytes = null \
                 where repository = $1 and digest = $2",
            )
            .bind(i64::from(given.header.repository))
            .bind(given.of.to_string())
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        // The request of a statement holds its body by its bytes, so it goes with them.
        self.statements
            .query(
                "update ledger.attempts set request = null \
                 where record = 'statements' and record_digest in \
                 (select record_digest from ledger.statements \
                 where repository = $1 and body = $2)",
            )
            .bind(i64::from(given.header.repository))
            .bind(given.of.to_string())
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        bind_base(
            self.statements
                .query(AssertSqlSafe(insert("removals", "of, reason", "$15, $16"))),
            &given.header,
            term,
            record.digest,
        )
        .bind(given.of.to_string())
        .bind(given.reason.as_str())
        .execute(&mut *transaction)
        .await
        .map_err(backend)?;
        transaction.commit().await.map_err(backend)?;
        Ok(record)
    }

    async fn raise_term(
        &self,
        takeover: NewTakeover,
    ) -> Result<Recorded<TakeoverRecord>, LedgerError> {
        takeover.spelled()?;
        self.take_over(takeover, false).await?.ok_or_else(|| {
            LedgerError::Backend("the operator's takeover was not recorded".to_owned())
        })
    }

    async fn change(
        &self,
        repository: Count,
        change: Count,
    ) -> Result<Option<ChangeHistory>, LedgerError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        // One snapshot for the change and what was added to it.
        self.statements
            .query("set transaction isolation level repeatable read, read only")
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        let rows = |table: &str| {
            AssertSqlSafe(format!(
                "{table} where repository = $1 and change = $2 order by generation"
            ))
        };
        let Some(row) = self
            .statements
            .query(AssertSqlSafe(format!(
                "{} where repository = $1 and change = $2",
                *CHANGES
            )))
            .bind(i64::from(repository))
            .bind(i64::from(change))
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?
        else {
            return Ok(None);
        };
        let versions = self
            .statements
            .query(rows(VERSIONS.as_str()))
            .bind(i64::from(repository))
            .bind(i64::from(change))
            .fetch_all(&mut *transaction)
            .await
            .map_err(backend)?;
        let statements = self
            .statements
            .query(rows(STATEMENTS.as_str()))
            .bind(i64::from(repository))
            .bind(i64::from(change))
            .fetch_all(&mut *transaction)
            .await
            .map_err(backend)?;
        transaction.commit().await.map_err(backend)?;
        Ok(Some(ChangeHistory {
            change: change_from(&row)?,
            versions: versions
                .iter()
                .map(version_from)
                .collect::<Result<_, _>>()?,
            statements: statements
                .iter()
                .map(statement_from)
                .collect::<Result<_, _>>()?,
        }))
    }

    async fn moves(
        &self,
        repository: Count,
        reference: &Text,
        after: Count,
    ) -> Result<Vec<Recorded<MoveRecord>>, LedgerError> {
        let rows = self
            .statements
            .query(AssertSqlSafe(format!(
                "{} where repository = $1 and ref = $2 and position > $3 order by position",
                *MOVES
            )))
            .bind(i64::from(repository))
            .bind(reference.as_bytes().to_vec())
            .bind(i64::from(after))
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        let mut filled = self
            .filled(repository, reference, after)
            .await?
            .into_iter()
            .peekable();
        rows.iter()
            .map(|row| {
                let position = count(row, "position")?;
                let mut own = Filled::new();
                while let Some((at, _, _)) = filled.peek() {
                    if *at > position {
                        break;
                    }
                    if let Some((at, requirement, statements)) = filled.next()
                        && at == position
                    {
                        own.insert(requirement, statements);
                    }
                }
                move_from(row, own)
            })
            .collect()
    }

    async fn move_at(
        &self,
        repository: Count,
        reference: &Text,
        position: Count,
    ) -> Result<Option<Recorded<MoveRecord>>, LedgerError> {
        let Some(row) = self
            .statements
            .query(AssertSqlSafe(format!(
                "{} where repository = $1 and ref = $2 and position = $3",
                *MOVES
            )))
            .bind(i64::from(repository))
            .bind(reference.as_bytes().to_vec())
            .bind(i64::from(position))
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?
        else {
            return Ok(None);
        };
        // The requirements filled are read from this position on, so its own come first.
        let before = Count::try_from(i64::from(position).saturating_sub(1)).map_err(exhausted)?;
        let filled = self
            .filled(repository, reference, before)
            .await?
            .into_iter()
            .take_while(|(at, _, _)| *at == position)
            .map(|(_, requirement, statements)| (requirement, statements))
            .collect();
        move_from(&row, filled).map(Some)
    }

    async fn session(
        &self,
        repository: Count,
        id: Id,
    ) -> Result<Option<Recorded<SessionRecord>>, LedgerError> {
        self.statements
            .query(AssertSqlSafe(format!(
                "{} where repository = $1 and id = $2::uuid",
                *SESSIONS
            )))
            .bind(i64::from(repository))
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?
            .as_ref()
            .map(session_from)
            .transpose()
    }

    async fn body(
        &self,
        repository: Count,
        digest: BodyDigest,
    ) -> Result<Option<BodyState>, LedgerError> {
        let kept: Option<(Option<Vec<u8>>, Option<Vec<u8>>)> = self
            .statements
            .query_as("select salt, bytes from ledger.bodies where repository = $1 and digest = $2")
            .bind(i64::from(repository))
            .bind(digest.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?;
        match kept {
            None => Ok(None),
            Some((Some(salt), Some(bytes))) => {
                let salt = <[u8; 32]>::try_from(salt)
                    .map_err(|_| unparsed("salt", "it is not 32 bytes"))?;
                Ok(Some(BodyState::Kept(Body::new(salt, bytes))))
            }
            Some(_) => {
                let row = self
                    .statements
                    .query(AssertSqlSafe(format!(
                        "{} where repository = $1 and of = $2",
                        *REMOVALS
                    )))
                    .bind(i64::from(repository))
                    .bind(digest.to_string())
                    .fetch_one(&self.pool)
                    .await
                    .map_err(backend)?;
                Ok(Some(BodyState::Removed(Box::new(removal_from(&row)?))))
            }
        }
    }

    async fn edits(
        &self,
        repository: Count,
        edits: EditsDigest,
    ) -> Result<Option<EditsRow>, LedgerError> {
        let row: Option<(i64, i64, i64)> = self
            .statements
            .query_as(
                "select first_change, first_version, count from ledger.edits \
                 where repository = $1 and edits = $2",
            )
            .bind(i64::from(repository))
            .bind(edits.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?;
        row.map(|(change, version, count)| {
            Ok(EditsRow {
                first: VersionRef {
                    change: Count::try_from(change).map_err(backend)?,
                    version: Count::try_from(version).map_err(backend)?,
                },
                count: Count::try_from(count).map_err(backend)?,
            })
        })
        .transpose()
    }

    async fn takeovers(&self) -> Result<Vec<Recorded<TakeoverRecord>>, LedgerError> {
        self.statements
            .query(AssertSqlSafe(format!("{} order by term", *TAKEOVERS)))
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?
            .iter()
            .map(takeover_from)
            .collect()
    }
}
