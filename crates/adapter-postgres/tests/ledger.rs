//! The ledger's records through the PostgreSQL adapter: the contract scenarios, a record changed
//! in the database, the term against the database's timeline, and the keys of its locks.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use adapter_postgres::{Database, PostgresLedger};
use ledger::domain::body::Body;
use ledger::domain::chain::{Broken, breaks};
use ledger::domain::digest::{CommitName, ContentDigest};
use ledger::domain::field::{Count, Id, Spelled, Text, Time};
use ledger::domain::lock::LockKey;
use ledger::domain::record::{
    About, Cause, Commit, Content, Header, Kind, NewChange, NewMove, NewRemoval, NewStatement,
    NewTakeover, Reason, Recorded,
};
use ledger::domain::who::Who;
use ledger::port::driven::ledger::{Attempt, Ledger, LedgerError};
use sqlx::{Connection, PgConnection};
use test_support::TestDatabase;
use test_support::contract::ledger::{self as contract, LedgerHarness};

/// A migrated database of its own and the ledger over it.
#[cfg(test)]
struct Postgres {
    ledger: Arc<PostgresLedger>,
    database: TestDatabase,
}

#[cfg(test)]
impl LedgerHarness for Postgres {
    async fn start() -> Self {
        let database = TestDatabase::new().await;
        let connected = Database::connect(&database.url(), 4).await.unwrap();
        connected.migrate().await.unwrap();
        Self {
            ledger: Arc::new(PostgresLedger::new(&connected)),
            database,
        }
    }

    fn ledger(&self) -> Arc<dyn Ledger> {
        self.ledger.clone()
    }
}

#[cfg(test)]
impl Postgres {
    async fn connection(&self) -> PgConnection {
        PgConnection::connect(&self.database.url()).await.unwrap()
    }
}

#[cfg(test)]
fn principal() -> Id {
    "01890a5d-ac96-774b-bcce-b302099a8057".parse().unwrap()
}

#[cfg(test)]
fn header(at: i64) -> Header {
    Header {
        repository: Count::ONE,
        at: Time::from_unix_micros(at).unwrap(),
        who: Who::principal(principal()),
    }
}

#[cfg(test)]
fn commit(byte: u8) -> Commit {
    Commit {
        name: CommitName::Sha1([byte; 20]),
        digest: ContentDigest::V1([byte; 32]),
    }
}

#[cfg(test)]
fn movement(before: Option<u8>, after: u8) -> NewMove {
    NewMove {
        header: header(i64::from(after)),
        reference: Text::from("main"),
        before: before.map(commit),
        after: Some(commit(after)),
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
    }
}

#[tokio::test]
async fn a_word_not_in_its_list_is_refused() {
    contract::a_word_not_in_its_list_is_refused::<Postgres>().await;
}

#[tokio::test]
async fn a_moves_lists_are_kept_each_once_in_their_order() {
    contract::a_moves_lists_are_kept_each_once_in_their_order::<Postgres>().await;
}

#[tokio::test]
async fn what_is_added_to_a_change_raises_its_generation_in_order() {
    contract::what_is_added_to_a_change_raises_its_generation_in_order::<Postgres>().await;
}

#[tokio::test]
async fn the_same_edits_have_one_row_that_keeps_the_first() {
    contract::the_same_edits_have_one_row_that_keeps_the_first::<Postgres>().await;
}

#[tokio::test]
async fn a_ref_moves_from_where_it_was_expected_without_gaps() {
    contract::a_ref_moves_from_where_it_was_expected_without_gaps::<Postgres>().await;
}

#[tokio::test]
async fn a_removed_body_leaves_the_digest_valid() {
    contract::a_removed_body_leaves_the_digest_valid::<Postgres>().await;
}

#[tokio::test]
async fn a_repeated_attempt_waits_for_the_first_and_gets_its_outcome() {
    contract::a_repeated_attempt_waits_for_the_first_and_gets_its_outcome::<Postgres>().await;
}

#[tokio::test]
async fn an_attempt_id_with_other_content_is_refused() {
    contract::an_attempt_id_with_other_content_is_refused::<Postgres>().await;
}

#[tokio::test]
async fn a_request_sent_again_gets_the_first_outcome_whatever_the_server_filled_in() {
    contract::a_request_sent_again_gets_the_first_outcome_whatever_the_server_filled_in::<Postgres>().await;
}

#[tokio::test]
async fn a_removed_body_takes_the_request_of_its_statement_with_it() {
    contract::a_removed_body_takes_the_request_of_its_statement_with_it::<Postgres>().await;
}

#[tokio::test]
async fn a_scope_that_is_not_utf8_is_kept_as_it_came() {
    contract::a_scope_that_is_not_utf8_is_kept_as_it_came::<Postgres>().await;
}

#[tokio::test]
async fn of_moves_that_make_a_ref_at_once_one_makes_it() {
    contract::of_moves_that_make_a_ref_at_once_one_makes_it::<Postgres>().await;
}

#[tokio::test]
async fn an_attempt_refused_for_a_word_is_recorded_when_sent_again_corrected() {
    contract::an_attempt_refused_for_a_word_is_recorded_when_sent_again_corrected::<Postgres>()
        .await;
}

#[tokio::test]
async fn an_attempt_that_did_nothing_is_judged_afresh() {
    contract::an_attempt_that_did_nothing_is_judged_afresh::<Postgres>().await;
}

#[tokio::test]
async fn a_repeat_without_an_attempt_id_is_a_new_statement() {
    contract::a_repeat_without_an_attempt_id_is_a_new_statement::<Postgres>().await;
}

#[tokio::test]
async fn the_operator_raises_the_term() {
    contract::the_operator_raises_the_term::<Postgres>().await;
}

#[tokio::test]
async fn a_session_keeps_who_vouches_for_each_field() {
    contract::a_session_keeps_who_vouches_for_each_field::<Postgres>().await;
}

#[tokio::test]
async fn a_move_changed_in_the_database_breaks_its_digest_and_the_next_ones() {
    let harness = Postgres::start().await;
    let ledger = harness.ledger();
    ledger
        .record_move(None, movement(None, 1), Vec::new())
        .await
        .unwrap();
    for after in 2..=3 {
        ledger
            .record_move(None, movement(Some(after - 1), after), Vec::new())
            .await
            .unwrap();
    }
    let main = Text::from("main");
    let kept = ledger.moves(Count::ONE, &main, Count::ZERO).await.unwrap();
    assert_eq!(breaks(&kept), Vec::new());

    // A field changed alone: the move's own digest no longer holds.
    let mut connection = harness.connection().await;
    sqlx::query("update ledger.moves set judge = 5 where position = 1")
        .execute(&mut connection)
        .await
        .unwrap();
    let changed = ledger.moves(Count::ONE, &main, Count::ZERO).await.unwrap();
    assert_eq!(changed[0].record.given.judge, Some(Count::new(5).unwrap()));
    assert_eq!(breaks(&changed), vec![Broken::Digest(Count::ONE)]);

    // Its digest made again to match: the next move no longer names it.
    let remade = Recorded::new(changed[0].record.clone());
    sqlx::query("update ledger.moves set record_digest = $1 where position = 1")
        .bind(remade.digest.bytes().to_vec())
        .execute(&mut connection)
        .await
        .unwrap();
    let rewritten = ledger.moves(Count::ONE, &main, Count::ZERO).await.unwrap();
    assert_eq!(
        breaks(&rewritten),
        vec![Broken::Previous(Count::new(2).unwrap())]
    );
}

#[tokio::test]
async fn a_word_a_newer_build_wrote_is_read_as_it_was_and_keeps_the_digest() {
    let harness = Postgres::start().await;
    let ledger = harness.ledger();
    ledger
        .raise_term(NewTakeover {
            at: header(1).at,
            who: Some(Who::principal(principal())),
            cause: Spelled::Known(Cause::Command),
        })
        .await
        .unwrap();
    let mut read = ledger.takeovers().await.unwrap();
    assert_eq!(read[0].record.given.cause, Spelled::Known(Cause::Command));

    // What a build that knows the word `restore` would have written.
    let mut newer = read.remove(0).record;
    newer.given.cause = "restore".parse().unwrap();
    let newer = Recorded::new(newer);
    let mut connection = harness.connection().await;
    sqlx::query("update ledger.takeovers set cause = 'restore', record_digest = $1")
        .bind(newer.digest.bytes().to_vec())
        .execute(&mut connection)
        .await
        .unwrap();
    let kept = ledger.takeovers().await.unwrap();
    assert_eq!(kept, vec![newer]);
    assert!(kept[0].holds());
    assert!(
        matches!(&kept[0].record.given.cause, Spelled::Unknown(word) if word.as_str() == "restore")
    );
}

#[tokio::test]
async fn a_conclusion_its_kind_does_not_take_yet_is_read_as_it_was_and_keeps_the_digest() {
    let harness = Postgres::start().await;
    let ledger = harness.ledger();
    let change = ledger
        .open_change(
            None,
            NewChange {
                header: header(0),
                owner: principal(),
            },
        )
        .await
        .unwrap()
        .record
        .change;
    let request = NewStatement {
        header: header(1),
        id: "01890a5d-ac96-774b-bcce-b302099a8058".parse().unwrap(),
        change,
        about: About::Change(change),
        kind: Kind::Request,
        content: Content::default(),
        replaces: None,
        body: None,
        used: None,
        signature: None,
        timestamp: None,
    };
    let mut written = request.clone();
    written.content.conclusion = Some("yes".parse().unwrap());
    assert!(matches!(
        ledger.add_statement(None, written, Vec::new()).await,
        Err(LedgerError::Unlisted(_))
    ));
    let mut newer = ledger
        .add_statement(None, request, Vec::new())
        .await
        .unwrap()
        .record;

    // What a build whose request takes `yes` would have written.
    newer.given.content.conclusion = Some("yes".parse().unwrap());
    let newer = Recorded::new(newer);
    let mut connection = harness.connection().await;
    sqlx::query("update ledger.statements set content_conclusion = 'yes', record_digest = $1")
        .bind(newer.digest.bytes().to_vec())
        .execute(&mut connection)
        .await
        .unwrap();
    let kept = ledger.change(Count::ONE, change).await.unwrap().unwrap();
    assert_eq!(kept.statements, vec![newer]);
    assert!(kept.statements[0].holds());
}

#[tokio::test]
async fn removing_a_body_empties_the_request_its_attempt_kept_and_keeps_the_row() {
    let harness = Postgres::start().await;
    let ledger = harness.ledger();
    let change = ledger
        .open_change(
            None,
            NewChange {
                header: header(0),
                owner: principal(),
            },
        )
        .await
        .unwrap()
        .record
        .change;
    let body = Body::new([1; 32], b"Mine to take back.".to_vec());
    let statement = NewStatement {
        header: header(1),
        id: "01890a5d-ac96-774b-bcce-b302099a8060".parse().unwrap(),
        change,
        about: About::Change(change),
        kind: Kind::Approve,
        content: Content {
            conclusion: Some("yes".parse().unwrap()),
            ..Content::default()
        },
        replaces: None,
        body: Some(body.digest()),
        used: None,
        signature: None,
        timestamp: None,
    };
    let attempt = Attempt {
        principal: principal(),
        id: "01890a5d-ac96-774b-bcce-b302099a8061".parse().unwrap(),
    };
    ledger
        .add_statement(Some(attempt), statement, vec![body.clone()])
        .await
        .unwrap();
    let mut connection = harness.connection().await;
    let requests = "select request from ledger.attempts";
    // The control: the request is kept while the body is.
    let kept: Vec<Option<Vec<u8>>> = sqlx::query_scalar(requests)
        .fetch_all(&mut connection)
        .await
        .unwrap();
    assert!(matches!(kept.as_slice(), [Some(_)]));

    ledger
        .remove_body(NewRemoval {
            header: header(2),
            of: body.digest(),
            reason: Reason::Personal,
        })
        .await
        .unwrap();
    let emptied: Vec<Option<Vec<u8>>> = sqlx::query_scalar(requests)
        .fetch_all(&mut connection)
        .await
        .unwrap();
    assert_eq!(emptied, vec![None]);
}

#[tokio::test]
async fn a_record_of_a_form_this_build_does_not_write_is_refused_not_read_as_its_own() {
    let harness = Postgres::start().await;
    let ledger = harness.ledger();
    let change = ledger
        .open_change(
            None,
            NewChange {
                header: header(0),
                owner: principal(),
            },
        )
        .await
        .unwrap()
        .record
        .change;
    let mut connection = harness.connection().await;
    let form: i64 = sqlx::query_scalar("select form from ledger.changes")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(form, 1);
    // The control: the record of form 1 is read back.
    assert!(ledger.change(Count::ONE, change).await.unwrap().is_some());

    sqlx::query("update ledger.changes set form = 2")
        .execute(&mut connection)
        .await
        .unwrap();
    assert!(matches!(
        ledger.change(Count::ONE, change).await,
        Err(LedgerError::Backend(reason)) if reason.contains("form")
    ));
}

#[tokio::test]
async fn a_write_on_another_timeline_raises_the_term_before_it_writes() {
    let harness = Postgres::start().await;
    let ledger = harness.ledger();
    let change = |at| NewChange {
        header: header(at),
        owner: principal(),
    };
    let before = ledger.open_change(None, change(1)).await.unwrap();
    assert_eq!(before.record.term, Count::ONE);

    // The term was taken on the database's own timeline, which a plain server keeps.
    let mut connection = harness.connection().await;
    let (held, now): (i64, i64) =
        sqlx::query_as("select timeline, ledger.timeline() from ledger.term")
            .fetch_one(&mut connection)
            .await
            .unwrap();
    assert_eq!(held, now);
    ledger.open_change(None, change(2)).await.unwrap();
    assert_eq!(ledger.takeovers().await.unwrap(), Vec::new());

    // A term taken on another timeline, as before a promotion or a recovery.
    sqlx::query("update ledger.term set timeline = timeline - 1")
        .execute(&mut connection)
        .await
        .unwrap();
    let after = ledger.open_change(None, change(3)).await.unwrap();
    let takeovers = ledger.takeovers().await.unwrap();
    assert_eq!(after.record.term, Count::new(2).unwrap());
    assert_eq!(takeovers.len(), 1);
    assert_eq!(
        (
            takeovers[0].record.term,
            takeovers[0].record.before,
            takeovers[0].record.given.cause.as_str()
        ),
        (Count::new(2).unwrap(), Count::ONE, "timeline")
    );
    assert!(takeovers[0].holds());
    let (held, now): (i64, i64) =
        sqlx::query_as("select timeline, ledger.timeline() from ledger.term")
            .fetch_one(&mut connection)
            .await
            .unwrap();
    assert_eq!(held, now);
}

#[tokio::test]
async fn the_ledgers_lock_keys_do_not_collide_with_the_one_integer_locks() {
    let harness = Postgres::start().await;
    let mut holder = harness.connection().await;
    let mut other = harness.connection().await;
    let keys = [
        LockKey::TERM,
        LockKey::permissions("acme"),
        LockKey::rules(7),
        LockKey::rules(-1),
    ];
    // The one 64-bit integer whose two halves are each key's kind and number, which is how
    // PostgreSQL would lay a two-integer key out if it kept the two forms together, and the
    // integers codehub's own locks name.
    for key in keys {
        let joined = (i64::from(key.kind) << 32) | i64::from(key.number as u32);
        for one in [joined, i64::from(key.number), i64::from(key.kind)] {
            sqlx::query("select pg_advisory_lock($1)")
                .bind(one)
                .execute(&mut holder)
                .await
                .unwrap();
        }
    }
    for key in keys {
        let taken: bool = sqlx::query_scalar("select pg_try_advisory_lock($1, $2)")
            .bind(key.kind)
            .bind(key.number)
            .fetch_one(&mut other)
            .await
            .unwrap();
        assert!(taken, "{key:?} waits for a lock of one integer");
    }

    // The control: the same two-integer key, held, is not taken by another session.
    let held: bool = sqlx::query_scalar("select pg_try_advisory_lock($1, $2)")
        .bind(LockKey::TERM.kind)
        .bind(LockKey::TERM.number)
        .fetch_one(&mut holder)
        .await
        .unwrap();
    assert!(!held);
}
