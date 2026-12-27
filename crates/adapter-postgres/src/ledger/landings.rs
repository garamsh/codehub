//! The first and the fourth step of a landing (ADR 0115, "A landing"), each one statement. The
//! fourth is the function `ledger.land` (migration `0053_landing.sql`), which takes the locks,
//! reads again what the landing rests on, and writes the rows built here.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};

use ledger::domain::body::{Body, Grant, Holder, Permissions};
use ledger::domain::canonical::{Object, Value};
use ledger::domain::digest::{CommitName, RecordDigest};
use ledger::domain::field::{Count, Text, Time};
use ledger::domain::landing::{
    Draft, Grounds, Held, Landed, Landing, LastMove, MAIN, Records, Term, Work,
};
use ledger::domain::lock::LockKey;
use ledger::domain::record::{
    ChangeRecord, Commit, FORM, Header, MoveRecord, NewTakeover, Recorded, RefPosition,
    VersionRecord, VersionRef,
};
use ledger::domain::who::Who;
use ledger::port::driven::landings::{Asked, Changed, Landings, Outcome};
use ledger::port::driven::ledger::{Attempt, LedgerError};
use sqlx::Row;
use sqlx::postgres::PgRow;

use super::changeset_log::outcome_unknown;
use super::{
    PostgresLedger, backend, commit, count, count_some, digest_bytes, exhausted, get, parsed,
    text_some, time, undoes,
};
use crate::retry;

/// The first step: one row, whatever is there.
const GROUNDS: &str = "select \
     a.id is not null as attempted, a.record, a.repository, a.draft, a.instance, \
     a.version as draft_version, d.position as landed_position, d.after_name as landed_name, \
     d.arrived_changes[1] as landed_change, d.arrived_versions[1] as landed_version, \
     d.undoes_ref, d.undoes_position, \
     t.term, t.timeline, ledger.timeline() as timeline_now, \
     ledger.micros(clock_timestamp()) as now, \
     (select target from refs where repository = $3 and name = 'main') as main, \
     l.position, l.name, l.digest, l.last_move, \
     (select position from ledger.refs where repository = $3 and ref = 'rules'::bytea) as rules, \
     nextval('ledger.change_numbers') as change, \
     coalesce((select number from organisation.permission_numbers where organisation = $4), 0) \
         as copy, \
     exists (select from members where organisation = $4 and principal = $1::uuid \
         and role = 'admin') as admin, \
     g.holders, g.prefixes \
     from (select 1) one \
     left join ledger.attempts a on a.principal = $1::uuid and a.id = $2::uuid \
     left join ledger.moves d on d.record_digest = a.record_digest \
     left join ledger.term t on true \
     left join ledger.refs l on l.repository = $3 and l.ref = 'main'::bytea \
     cross join lateral ( \
         select array_agg(team) as holders, array_agg(prefix) as prefixes \
         from (select null::text as team, prefix from grants \
             where organisation = $4 and principal = $1::uuid and repository = $3 \
                 and access = 'write' \
             union all \
             select h.team, h.prefix from team_grants h \
             join team_members m on m.organisation = h.organisation and m.team = h.team \
             where h.organisation = $4 and m.principal = $1::uuid and h.repository = $3 \
                 and h.access = 'write') held) g";

/// The move a commit arrived with.
const ARRIVED_AT: &str = "select max(position) as position from ledger.moves \
     where repository = $1 and after_name = $2 and ref = $3 and arrived_changes <> '{}'";

/// The fourth step.
const LAND: &str = "select answer, name, \"position\", change, version, draft, instance, \
     draft_version from ledger.land($1::text::jsonb)";

fn landed(row: &PgRow, columns: [&str; 4], work: Work) -> Result<Landed, LedgerError> {
    let [name, position, change, version] = columns;
    Ok(Landed {
        work,
        name: parsed(row, name)?.ok_or_else(|| backend("a landing's move names no commit"))?,
        position: count(row, position)?,
        arrived: VersionRef {
            change: count(row, change)?,
            version: count(row, version)?,
        },
    })
}

/// The work kept with the attempt of `row`, whose move undoes `undoes`.
fn work(row: &PgRow, repository: Count, undoes: Option<RefPosition>) -> Result<Work, LedgerError> {
    let draft = match (
        text_some(row, "draft")?,
        count_some(row, "instance")?,
        count_some(row, "draft_version")?,
    ) {
        (Some(name), Some(instance), Some(version)) => Some(Draft {
            name,
            instance,
            version,
        }),
        _ => None,
    };
    Ok(Work {
        repository,
        draft,
        undoes,
    })
}

fn held(row: &PgRow, asked: &Asked) -> Result<Held, LedgerError> {
    let holders: Option<Vec<Option<String>>> = get(row, "holders")?;
    let prefixes: Option<Vec<Vec<u8>>> = get(row, "prefixes")?;
    let grants = holders
        .into_iter()
        .flatten()
        .zip(prefixes.into_iter().flatten())
        .map(|(team, prefix)| Grant {
            holder: team.map_or(Holder::Principal(asked.attempt.principal), |team| {
                Holder::Team(Text::from(team.as_str()))
            }),
            action: Text::from("write"),
            prefix: Text::new(prefix),
        })
        .collect();
    Ok(Held {
        copy: count(row, "copy")?,
        admin: get(row, "admin")?,
        grants,
    })
}

/// The grounds of `row`, or none where the term is to be taken first.
fn grounds(row: &PgRow, asked: &Asked) -> Result<Option<Grounds>, LedgerError> {
    let (term, timeline) = (count_some(row, "term")?, count_some(row, "timeline")?);
    let (Some(term), Some(timeline)) = (term, timeline) else {
        return Ok(None);
    };
    if timeline != count(row, "timeline_now")? {
        return Ok(None);
    }
    let landed = if get(row, "attempted")? {
        let record: Option<String> = get(row, "record")?;
        let repository = count_some(row, "repository")?;
        if record.as_deref() != Some("moves")
            || repository != Some(asked.repository)
            || count_some(row, "landed_change")?.is_none()
        {
            return Err(LedgerError::AttemptReused);
        }
        Some(landed(
            row,
            [
                "landed_name",
                "landed_position",
                "landed_change",
                "landed_version",
            ],
            work(row, asked.repository, undoes(row)?)?,
        )?)
    } else {
        None
    };
    let main: Option<Vec<u8>> = get(row, "main")?;
    let last = match (
        count_some(row, "position")?,
        get::<Option<Vec<u8>>>(row, "last_move")?,
    ) {
        (Some(position), Some(digest)) => Some(LastMove {
            position,
            after: commit(row, "name", "digest")?,
            digest: digest_bytes("last_move", digest)?,
        }),
        _ => None,
    };
    Ok(Some(Grounds {
        landed,
        term: Term { term, timeline },
        now: time(row, "now")?,
        main: main
            .map(|target| {
                <[u8; 32]>::try_from(target)
                    .map(CommitName::Stored)
                    .map_err(|_| backend("a ref's target is not 32 bytes"))
            })
            .transpose()?,
        last,
        rules: count_some(row, "rules")?,
        change: count(row, "change")?,
        held: held(row, asked)?,
    }))
}

/// `bytes` as PostgreSQL reads them from text.
fn bytea(bytes: &[u8]) -> Value {
    let mut text = String::with_capacity(2 + bytes.len() * 2);
    text.push_str("\\x");
    for byte in bytes {
        text.push_str(&format!("{byte:02x}"));
    }
    Value::Text(text)
}

fn text(value: impl ToString) -> Value {
    Value::Text(value.to_string())
}

/// The columns of who under `prefix`.
fn who_row(row: &mut Object, prefix: &str, who: &Who) {
    let mut set = |column: &str, value: Option<Value>| {
        row.set_some(format!("{prefix}_{column}"), value);
    };
    let actor = who.actor.as_ref();
    let proof = who.proof.as_ref();
    set("principal", Some(who.principal.value()));
    set(
        "actor_issuer",
        actor.map(|actor| bytea(actor.issuer.as_bytes())),
    );
    set(
        "actor_subject",
        actor.map(|actor| bytea(actor.subject.as_bytes())),
    );
    set("session", who.session.map(text));
    set("proof_method", proof.map(|proof| proof.method.value()));
    set(
        "proof_issuer",
        proof.map(|proof| bytea(proof.issuer.as_bytes())),
    );
    set(
        "proof_verified_at",
        proof.map(|proof| proof.verified_at.value()),
    );
    set(
        "proof_signed_in_at",
        proof.and_then(|proof| proof.signed_in_at).map(Time::value),
    );
    set(
        "proof_for_this",
        proof.map(|proof| Value::Bool(proof.for_this)),
    );
    set(
        "scope",
        Some(Value::List(
            who.scope
                .iter()
                .map(|scope| bytea(scope.as_bytes()))
                .collect(),
        )),
    );
}

/// The columns every record of a repository has.
fn header_row(header: &Header, term: Count, digest: RecordDigest) -> Object {
    let mut row = Object::new();
    row.set("repository", header.repository.value());
    row.set("term", term.value());
    row.set("at", header.at.value());
    row.set("form", FORM.value());
    row.set("record_digest", bytea(&digest.bytes()));
    who_row(&mut row, "who", &header.who);
    row
}

fn change_row(change: &Recorded<ChangeRecord>, version: &VersionRecord) -> Value {
    let record = &change.record;
    let mut row = header_row(&record.given.header, record.term, change.digest);
    row.set("change", record.change.value());
    row.set("owner", record.given.owner.value());
    row.set("generation", version.generation.value());
    row.set("versions", version.version.value());
    Value::Object(row)
}

fn version_row(version: &Recorded<VersionRecord>) -> Value {
    let record = &version.record;
    let given = &record.given;
    let mut row = header_row(&given.header, record.term, version.digest);
    row.set("change", given.change.value());
    row.set("version", record.version.value());
    row.set("generation", record.generation.value());
    row.set("name", given.name.value());
    row.set("digest", given.digest.value());
    row.set_some("edits", given.edits.map(|edits| edits.value()));
    row.set_some(
        "first_change",
        record.first.map(|first| first.change.value()),
    );
    row.set_some(
        "first_version",
        record.first.map(|first| first.version.value()),
    );
    row.set("made_how", given.made.how.value());
    let of = |text: &Option<Text>| text.as_ref().map(|text| bytea(text.as_bytes()));
    row.set_some("made_tool", of(&given.made.tool));
    row.set_some("made_tool_version", of(&given.made.tool_version));
    Value::Object(row)
}

fn commit_row(row: &mut Object, [name, digest]: [&str; 2], commit: Option<&Commit>) {
    row.set_some(name, commit.map(|commit| commit.name.value()));
    row.set_some(digest, commit.map(|commit| commit.digest.value()));
}

/// The row of a move that a landing writes, which reads no edits row and no other ref.
fn move_row(movement: &Recorded<MoveRecord>) -> Value {
    let record = &movement.record;
    let given = &record.given;
    let mut row = header_row(&given.header, record.term, movement.digest);
    let list = |counts: Vec<Count>| Value::List(counts.into_iter().map(Count::value).collect());
    let changes = |refs: &BTreeSet<VersionRef>| list(refs.iter().map(|at| at.change).collect());
    let versions = |refs: &BTreeSet<VersionRef>| list(refs.iter().map(|at| at.version).collect());
    row.set("ref", bytea(given.reference.as_bytes()));
    row.set("position", record.position.value());
    commit_row(
        &mut row,
        ["before_name", "before_digest"],
        given.before.as_ref(),
    );
    commit_row(
        &mut row,
        ["after_name", "after_digest"],
        given.after.as_ref(),
    );
    row.set_some(
        "previous",
        record.previous.map(|digest| bytea(&digest.bytes())),
    );
    row.set("arrived_changes", changes(&given.arrived));
    row.set("arrived_versions", versions(&given.arrived));
    row.set("left_changes", changes(&given.left));
    row.set("left_versions", versions(&given.left));
    if let Some(undoes) = &given.undoes {
        row.set("undoes_ref", bytea(undoes.reference.as_bytes()));
        row.set("undoes_position", undoes.position.value());
    }
    row.set_some("rules_position", given.rules.map(Count::value));
    row.set_some("judge", given.judge.map(Count::value));
    row.set(
        "generations_changes",
        list(given.generations.iter().map(|read| read.change).collect()),
    );
    row.set(
        "generations_generations",
        list(
            given
                .generations
                .iter()
                .map(|read| read.generation)
                .collect(),
        ),
    );
    for column in [
        "edits_read_edits",
        "edits_read_counts",
        "refs_refs",
        "refs_positions",
    ] {
        row.set(column, Value::List(Vec::new()));
    }
    row.set_some("used", given.used.map(|used| used.value()));
    Value::Object(row)
}

fn body_row(repository: Count, body: &Body) -> Value {
    let mut row = Object::new();
    row.set("repository", repository.value());
    row.set("digest", text(body.digest()));
    row.set("salt", bytea(&body.salt()));
    row.set("bytes", bytea(body.bytes()));
    Value::Object(row)
}

fn attempt_row(attempt: Attempt, work: &Work, movement: RecordDigest) -> Value {
    let mut row = Object::new();
    row.set("principal", attempt.principal.value());
    row.set("id", attempt.id.value());
    row.set("request", bytea(&work.request().bytes()));
    row.set("record", text("moves"));
    row.set("record_digest", bytea(&movement.bytes()));
    row.set("repository", work.repository.value());
    if let Some(draft) = &work.draft {
        row.set("draft", bytea(draft.name.as_bytes()));
        row.set("instance", draft.instance.value());
        row.set("version", draft.version.value());
    }
    Value::Object(row)
}

/// The call's argument: the keys of the locks, what was read, and the rows.
fn argument(attempt: Attempt, landing: &Landing, records: &Records) -> Result<String, LedgerError> {
    let grounds = &landing.grounds;
    let stored = |name: CommitName| match name {
        CommitName::Stored(bytes) => Ok(bytea(&bytes)),
        CommitName::Sha1(_) | CommitName::Sha256(_) => {
            Err(backend("the store of today names no commit as Git does"))
        }
    };
    let organisation = std::str::from_utf8(landing.organisation.as_bytes()).map_err(backend)?;
    let permissions = LockKey::permissions(organisation).number;
    let rules = LockKey::rules(i64::from(landing.work.repository)).number;
    let grants = match &landing.used.permissions {
        Permissions::Grants { grants, .. } => grants.clone(),
        Permissions::Questions(_) | Permissions::Nobodys => BTreeSet::new(),
    };
    let role = Grant::admin(landing.who.principal);

    let mut call = Object::new();
    // A key may be negative, which a count is not, so both are written as text.
    call.set("permissions_lock", text(permissions));
    call.set("rules_lock", text(rules));
    call.set("organisation", text(organisation));
    call.set("term", grounds.term.term.value());
    call.set_some("rules", grounds.rules.map(Count::value));
    call.set("admin", Value::Bool(grants.contains(&role)));
    call.set(
        "grants",
        Value::List(
            grants
                .iter()
                .filter(|grant| **grant != role)
                .map(|grant| {
                    let mut row = Object::new();
                    if let Holder::Team(team) = &grant.holder {
                        row.set("team", text(String::from_utf8_lossy(team.as_bytes())));
                    }
                    row.set("prefix", bytea(grant.prefix.as_bytes()));
                    row.set(
                        "access",
                        text(String::from_utf8_lossy(grant.action.as_bytes())),
                    );
                    Value::Object(row)
                })
                .collect(),
        ),
    );
    call.set_some("answers_until", landing.answers_until.map(Time::value));
    call.set("held_until", landing.held_until.value());
    call.set_some(
        "expected",
        landing.before.map(|at| stored(at.name)).transpose()?,
    );
    call.set("target", stored(landing.after.name)?);
    call.set_some(
        "last_move",
        grounds.last.map(|last| bytea(&last.digest.bytes())),
    );

    let movement = &records.movement;
    call.set(
        "attempt",
        attempt_row(attempt, &landing.work, movement.digest),
    );
    call.set(
        "change",
        change_row(&records.change, &records.version.record),
    );
    call.set("version", version_row(&records.version));
    call.set("used", body_row(landing.work.repository, &records.used));
    call.set(
        "moves",
        Value::List(
            records
                .unrecorded
                .iter()
                .chain([movement])
                .map(move_row)
                .collect(),
        ),
    );
    let mut moved = Object::new();
    moved.set("repository", landing.work.repository.value());
    moved.set("ref", bytea(MAIN.as_bytes()));
    moved.set("position", movement.record.position.value());
    commit_row(&mut moved, ["name", "digest"], Some(&landing.after));
    moved.set("last_move", bytea(&movement.digest.bytes()));
    call.set("moved", Value::Object(moved));
    String::from_utf8(Value::Object(call).canonical()).map_err(backend)
}

#[async_trait::async_trait]
impl Landings for PostgresLedger {
    async fn grounds(&self, asked: &Asked) -> Result<Grounds, LedgerError> {
        let organisation = std::str::from_utf8(asked.organisation.as_bytes()).map_err(backend)?;
        for _ in 0..2 {
            let row = retry::idempotent(|| async {
                self.statements
                    .query(GROUNDS)
                    .bind(asked.attempt.principal.to_string())
                    .bind(asked.attempt.id.to_string())
                    .bind(i64::from(asked.repository))
                    .bind(organisation)
                    .fetch_one(&self.pool)
                    .await
            })
            .await
            .map_err(backend)?;
            if let Some(grounds) = grounds(&row, asked)? {
                return Ok(grounds);
            }
            // The first write of an installation takes the term, and one after a promotion
            // records the takeover.
            let now = time(&row, "now")?;
            if count_some(&row, "term")?.is_some() {
                self.take_over(NewTakeover::timeline(now), true).await?;
            } else {
                let (transaction, _) = self.begin(now).await?;
                transaction.commit().await.map_err(backend)?;
            }
        }
        Err(LedgerError::Backend(
            "the database's timeline changed again while the term was raised".to_owned(),
        ))
    }

    async fn land(&self, attempt: Attempt, landing: &Landing) -> Result<Outcome, LedgerError> {
        landing.who.spelled()?;
        landing.made.how.known()?;
        if !landing.names_permissions() {
            return Err(LedgerError::Nobodys);
        }
        let mut first = None;
        // Twice: a row of the same edits names the first version for ever.
        for _ in 0..2 {
            let records = landing.records(first).map_err(exhausted)?;
            let argument = argument(attempt, landing, &records)?;
            // Idempotent by the attempt, which a call that went through before has taken.
            let sent = AtomicBool::new(false);
            let row = retry::idempotent(|| async {
                self.statements
                    .query(LAND)
                    .bind(argument.as_str())
                    .fetch_one(&self.pool)
                    .await
                    .inspect_err(|error| {
                        if outcome_unknown(error) {
                            sent.store(true, Ordering::Relaxed);
                        }
                    })
            })
            .await
            .map_err(|error| {
                // Any of the calls may have gone through, whatever the last one met.
                if sent.load(Ordering::Relaxed) {
                    LedgerError::Unknown(error.to_string())
                } else {
                    backend(error)
                }
            })?;
            let answer: String = row.try_get("answer").map_err(backend)?;
            let this = ["name", "position", "change", "version"];
            return Ok(match answer.as_str() {
                "landed" => Outcome::Landed(landed(&row, this, landing.work.clone())?),
                "repeated" => {
                    // The function answered so only where the two undo the same.
                    let undoes = landing.work.undoes.clone();
                    let work = work(&row, landing.work.repository, undoes)?;
                    Outcome::Landed(landed(&row, this, work)?)
                }
                "reused" => return Err(LedgerError::AttemptReused),
                "moved" => Outcome::Moved(parsed(&row, "name")?),
                "term" => Outcome::Changed(Changed::Term),
                "rules" => Outcome::Changed(Changed::Rules),
                "permissions" => Outcome::Changed(Changed::Permissions),
                "expired" => Outcome::Expired,
                "edits" => {
                    first = Some(VersionRef {
                        change: count(&row, "change")?,
                        version: count(&row, "version")?,
                    });
                    continue;
                }
                other => return Err(backend(format!("ledger.land answered {other}"))),
            });
        }
        Err(backend("the first version of the edits changed"))
    }

    async fn arrived_at(
        &self,
        repository: Count,
        commit: &CommitName,
    ) -> Result<Option<Count>, LedgerError> {
        let row = retry::idempotent(|| async {
            self.statements
                .query(ARRIVED_AT)
                .bind(i64::from(repository))
                .bind(commit.to_string())
                .bind(MAIN.as_bytes())
                .fetch_one(&self.pool)
                .await
        })
        .await
        .map_err(backend)?;
        count_some(&row, "position")
    }
}
