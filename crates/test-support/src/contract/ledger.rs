//! The ledger's records (ADR 0115) through any adapter of its port.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::Arc;

use futures_util::future::join_all;
use ledger::domain::body::{Body, Grant, Holder, Permissions, Used};
use ledger::domain::chain::breaks;
use ledger::domain::digest::{CommitName, ContentDigest, EditsDigest, RecordDigest};
use ledger::domain::edits::{ChangedPath, Entry};
use ledger::domain::field::{Count, Id, Spelled, Text, Time, Unlisted};
use ledger::domain::in_force::in_force;
use ledger::domain::record::{
    About, ChangeGeneration, Commit, Content, EditsRead, Header, Kind, Made, NewChange, NewMove,
    NewRemoval, NewSession, NewStatement, NewTakeover, NewVersion, Reason, Recorded, RefPosition,
    VersionRef, Vouched, VouchedBy,
};
use ledger::domain::who::{Proof, Who};
use ledger::port::driven::ledger::{Attempt, BodyState, EditsRow, Ledger, LedgerError};

/// What runs the scenarios over one adapter of the ledger's port, with records of its own.
pub trait LedgerHarness: Sized + Send + Sync {
    /// A harness over an empty ledger.
    fn start() -> impl Future<Output = Self> + Send;

    /// The ledger.
    fn ledger(&self) -> Arc<dyn Ledger>;
}

const REPOSITORY: Count = Count::ONE;

fn count(value: u64) -> Count {
    Count::new(value).unwrap()
}

/// The id ending in `n`.
fn id(n: u16) -> Id {
    format!("01890a5d-ac96-774b-bcce-b302099a{n:04x}")
        .parse()
        .unwrap()
}

fn header(at: i64) -> Header {
    Header {
        repository: REPOSITORY,
        at: Time::from_unix_micros(1_767_323_045_000_000 + at).unwrap(),
        who: Who::principal(id(1)),
    }
}

fn commit(byte: u8) -> Commit {
    Commit {
        name: CommitName::Sha1([byte; 20]),
        digest: ContentDigest::V1([byte; 32]),
    }
}

fn edits(content: &[u8]) -> Option<EditsDigest> {
    EditsDigest::of([ChangedPath {
        path: b"a.txt".to_vec(),
        before: None,
        after: Some(Entry::file(false, content)),
    }])
}

async fn open(ledger: &dyn Ledger) -> Count {
    ledger
        .open_change(
            None,
            NewChange {
                header: header(0),
                owner: id(1),
            },
        )
        .await
        .unwrap()
        .record
        .change
}

fn version(change: Count, byte: u8, edits: Option<EditsDigest>) -> NewVersion {
    NewVersion {
        header: header(i64::from(byte)),
        change,
        name: commit(byte).name,
        digest: commit(byte).digest,
        edits,
        made: Made {
            how: "sealed".parse().unwrap(),
            tool: Some(Text::from("ch")),
            tool_version: None,
        },
        from: None,
    }
}

fn approval(n: u16, change: Count, about: About) -> NewStatement {
    NewStatement {
        header: header(i64::from(n)),
        id: id(n),
        change,
        about,
        kind: Kind::Approve,
        content: Content {
            conclusion: Some("yes".parse().unwrap()),
            ..Content::default()
        },
        replaces: None,
        body: None,
        used: None,
        signature: None,
        timestamp: None,
    }
}

fn about(byte: u8, version: u64) -> About {
    About::Version {
        version: count(version),
        commit: commit(byte),
    }
}

fn movement(before: Option<u8>, after: Option<u8>) -> NewMove {
    NewMove {
        header: header(0),
        reference: Text::from("main"),
        before: before.map(commit),
        after: after.map(commit),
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

/// Every version and statement raises its change's generation, in the order they were added, and
/// each record keeps the term and the digest its fields give.
pub async fn what_is_added_to_a_change_raises_its_generation_in_order<H: LedgerHarness>() {
    let harness = H::start().await;
    let ledger = harness.ledger();
    let (first, second) = (open(&*ledger).await, open(&*ledger).await);
    assert_ne!(first, second);

    let one = ledger
        .add_version(None, version(first, 1, edits(b"one")))
        .await
        .unwrap();
    let said = ledger
        .add_statement(None, approval(10, first, about(1, 1)), Vec::new())
        .await
        .unwrap();
    let two = ledger
        .add_version(None, version(first, 2, edits(b"two")))
        .await
        .unwrap();
    assert_eq!(
        (one.record.generation, one.record.version, one.record.term),
        (count(1), count(1), Count::ONE)
    );
    assert_eq!(said.record.generation, count(2));
    assert_eq!(
        (two.record.generation, two.record.version),
        (count(3), count(2))
    );

    let history = ledger.change(REPOSITORY, first).await.unwrap().unwrap();
    assert_eq!(history.versions, vec![one, two]);
    assert_eq!(history.statements, vec![said]);
    assert!(history.change.holds());
    assert!(history.versions.iter().all(Recorded::holds));
    assert!(history.statements.iter().all(Recorded::holds));
    assert_eq!(
        ledger.change(REPOSITORY, count(999_999)).await.unwrap(),
        None
    );

    // A statement about a version names its commit as recorded; another commit is refused.
    assert_eq!(
        ledger
            .add_statement(None, approval(11, first, about(9, 1)), Vec::new())
            .await,
        Err(LedgerError::NoSuchVersion)
    );
    assert_eq!(
        ledger
            .add_version(None, version(count(999_999), 3, None))
            .await,
        Err(LedgerError::NoSuchChange)
    );
}

/// The first version with some edits keeps the one row of those edits, and every version with
/// them raises its count.
pub async fn the_same_edits_have_one_row_that_keeps_the_first<H: LedgerHarness>() {
    let harness = H::start().await;
    let ledger = harness.ledger();
    let (first, second) = (open(&*ledger).await, open(&*ledger).await);
    let same = edits(b"same");

    let original = ledger
        .add_version(None, version(first, 1, same))
        .await
        .unwrap();
    let carried = ledger
        .add_version(None, version(second, 2, same))
        .await
        .unwrap();
    let nothing = ledger
        .add_version(None, version(second, 3, None))
        .await
        .unwrap();

    let first_version = original.record.reference();
    assert_eq!(original.record.first, Some(first_version));
    assert_eq!(carried.record.first, Some(first_version));
    assert_eq!(nothing.record.first, None);
    assert_eq!(
        ledger.edits(REPOSITORY, same.unwrap()).await.unwrap(),
        Some(EditsRow {
            first: first_version,
            count: count(2),
        })
    );
    assert_eq!(
        ledger
            .edits(REPOSITORY, edits(b"other").unwrap())
            .await
            .unwrap(),
        None
    );
}

/// A ref moves only from where the move expects it, at the next position, naming the move before
/// it; a deleted ref made again goes on where it stopped.
pub async fn a_ref_moves_from_where_it_was_expected_without_gaps<H: LedgerHarness>() {
    let harness = H::start().await;
    let ledger = harness.ledger();
    let made = ledger
        .record_move(None, movement(None, Some(1)), Vec::new())
        .await
        .unwrap();
    let moved = ledger
        .record_move(None, movement(Some(1), Some(2)), Vec::new())
        .await
        .unwrap();
    assert_eq!(
        (made.record.position, made.record.previous),
        (count(1), None)
    );
    assert_eq!(
        (moved.record.position, moved.record.previous),
        (count(2), Some(made.digest))
    );

    assert_eq!(
        ledger
            .record_move(None, movement(Some(1), Some(3)), Vec::new())
            .await,
        Err(LedgerError::Moved {
            current: Some(commit(2)),
        })
    );
    assert_eq!(
        ledger
            .record_move(None, movement(None, Some(3)), Vec::new())
            .await,
        Err(LedgerError::Moved {
            current: Some(commit(2)),
        })
    );

    let deleted = ledger
        .record_move(None, movement(Some(2), None), Vec::new())
        .await
        .unwrap();
    let again = ledger
        .record_move(None, movement(None, Some(4)), Vec::new())
        .await
        .unwrap();
    assert_eq!(deleted.record.position, count(3));
    assert_eq!(
        (again.record.position, again.record.previous),
        (count(4), Some(deleted.digest))
    );

    let main = Text::from("main");
    let all = ledger.moves(REPOSITORY, &main, Count::ZERO).await.unwrap();
    assert_eq!(all.len(), 4);
    assert_eq!(breaks(&all), Vec::new());
    assert_eq!(
        ledger.moves(REPOSITORY, &main, count(2)).await.unwrap(),
        vec![deleted, again]
    );
}

/// A grant that lets principal 1 write everywhere.
fn writes() -> Grant {
    Grant {
        holder: Holder::Principal(id(1)),
        action: Text::from("write"),
        prefix: Text::from(""),
    }
}

/// Removing a body keeps its digest, so the statement that names it keeps its own, and records
/// who removed it.
pub async fn a_removed_body_leaves_the_digest_valid<H: LedgerHarness>() {
    let harness = H::start().await;
    let ledger = harness.ledger();
    let change = open(&*ledger).await;
    let body = Body::new([0x11; 32], b"Looks right.".to_vec());
    let used = Body::new(
        [0x22; 32],
        Used {
            paths: BTreeSet::from([Text::from("a.txt")]),
            permissions: Permissions::Grants {
                copy: count(9),
                grants: BTreeSet::from([writes()]),
            },
        }
        .bytes(),
    );
    let mut statement = approval(20, change, About::Change(change));
    statement.body = Some(body.digest());
    statement.used = Some(used.digest());

    // The bodies given must be those named: one missing is refused.
    assert_eq!(
        ledger
            .add_statement(None, statement.clone(), vec![body.clone()])
            .await,
        Err(LedgerError::Bodies)
    );
    let said = ledger
        .add_statement(None, statement, vec![body.clone(), used.clone()])
        .await
        .unwrap();
    assert_eq!(
        ledger.body(REPOSITORY, body.digest()).await.unwrap(),
        Some(BodyState::Kept(body.clone()))
    );

    let removal = ledger
        .remove_body(NewRemoval {
            header: header(30),
            of: body.digest(),
            reason: Reason::Personal,
        })
        .await
        .unwrap();
    assert!(removal.holds());
    assert_eq!(
        ledger.body(REPOSITORY, body.digest()).await.unwrap(),
        Some(BodyState::Removed(Box::new(removal)))
    );
    assert_eq!(
        ledger.body(REPOSITORY, used.digest()).await.unwrap(),
        Some(BodyState::Kept(used))
    );

    let history = ledger.change(REPOSITORY, change).await.unwrap().unwrap();
    assert_eq!(history.statements, vec![said.clone()]);
    assert!(said.holds());
    assert_eq!(
        ledger
            .remove_body(NewRemoval {
                header: header(31),
                of: body.digest(),
                reason: Reason::Personal,
            })
            .await,
        Err(LedgerError::NoSuchBody)
    );
}

/// Repeats of one attempt, sent at once, wait for the first and all get its outcome; one record is
/// made.
pub async fn a_repeated_attempt_waits_for_the_first_and_gets_its_outcome<H: LedgerHarness>() {
    let harness = H::start().await;
    let ledger = harness.ledger();
    let change = open(&*ledger).await;
    let attempt = Attempt {
        principal: id(1),
        id: id(100),
    };
    let statement = approval(30, change, About::Change(change));

    let answers = join_all((0..8).map(|_| {
        let ledger = Arc::clone(&ledger);
        let statement = statement.clone();
        async move {
            ledger
                .add_statement(Some(attempt), statement, Vec::new())
                .await
        }
    }))
    .await;
    let first = answers[0].clone().unwrap();
    assert!(answers.iter().all(|answer| answer.as_ref() == Ok(&first)));
    assert_eq!(
        ledger
            .add_statement(Some(attempt), statement, Vec::new())
            .await,
        Ok(first.clone())
    );

    let history = ledger.change(REPOSITORY, change).await.unwrap().unwrap();
    assert_eq!(history.statements, vec![first]);
    assert_eq!(history.statements[0].record.generation, count(1));
}

/// The same attempt id with other content is refused, whatever it asks for; the same content
/// under another id is a new record.
pub async fn an_attempt_id_with_other_content_is_refused<H: LedgerHarness>() {
    let harness = H::start().await;
    let ledger = harness.ledger();
    let change = open(&*ledger).await;
    let attempt = Attempt {
        principal: id(1),
        id: id(101),
    };
    ledger
        .add_statement(
            Some(attempt),
            approval(40, change, About::Change(change)),
            Vec::new(),
        )
        .await
        .unwrap();

    let mut other = approval(41, change, About::Change(change));
    other.kind = Kind::Request;
    other.content.conclusion = None;
    assert_eq!(
        ledger
            .add_statement(Some(attempt), other.clone(), Vec::new())
            .await,
        Err(LedgerError::AttemptReused)
    );
    assert_eq!(
        ledger
            .open_change(
                Some(attempt),
                NewChange {
                    header: header(0),
                    owner: id(1),
                }
            )
            .await,
        Err(LedgerError::AttemptReused)
    );

    // The control: the same content under another id, or the same id of another principal.
    let elsewhere = Attempt {
        principal: id(2),
        id: id(101),
    };
    let accepted = ledger
        .add_statement(Some(elsewhere), other, Vec::new())
        .await
        .unwrap();
    assert_eq!(accepted.record.generation, count(2));
}

/// A statement sent again under its attempt id after a broken connection gets the first outcome,
/// though the server saw it and verified who it was later, gave it another id, drew other random
/// bytes for its body and found other permissions; other content under the id is refused.
pub async fn a_request_sent_again_gets_the_first_outcome_whatever_the_server_filled_in<
    H: LedgerHarness,
>() {
    let harness = H::start().await;
    let ledger = harness.ledger();
    let change = open(&*ledger).await;
    let attempt = Attempt {
        principal: id(1),
        id: id(103),
    };
    let sent = |n: u16, salt: u8, text: &[u8]| {
        let body = Body::new([salt; 32], text.to_vec());
        let permissions = Used {
            paths: BTreeSet::from([Text::from("a")]),
            permissions: Permissions::Grants {
                copy: count(u64::from(salt)),
                grants: BTreeSet::from([writes()]),
            },
        };
        let used = Body::new([salt; 32], permissions.bytes());
        let mut statement = approval(n, change, About::Change(change));
        statement.header.who = Who {
            proof: Some(ledger::domain::who::Proof {
                method: "bearer".parse().unwrap(),
                issuer: Text::from("https://id.example.invalid"),
                verified_at: Time::from_unix_micros(1_767_323_045_000_000 + i64::from(n)).unwrap(),
                signed_in_at: None,
                for_this: false,
            }),
            scope: BTreeSet::from([Text::from("repo:read")]),
            ..Who::principal(id(1))
        };
        statement.body = Some(body.digest());
        statement.used = Some(used.digest());
        (statement, vec![body, used])
    };
    let (first, bodies) = sent(70, 1, b"Looks right.");
    let recorded = ledger
        .add_statement(Some(attempt), first, bodies)
        .await
        .unwrap();

    let (again, bodies) = sent(71, 2, b"Looks right.");
    assert_ne!(again.header.at, recorded.record.given.header.at);
    assert_ne!(again.body, recorded.record.given.body);
    assert_eq!(
        ledger.add_statement(Some(attempt), again, bodies).await,
        Ok(recorded.clone())
    );

    // The control: a body of other bytes is other content, and is refused.
    let (other, bodies) = sent(72, 2, b"Looks wrong.");
    assert_eq!(
        ledger.add_statement(Some(attempt), other, bodies).await,
        Err(LedgerError::AttemptReused)
    );
    let history = ledger.change(REPOSITORY, change).await.unwrap().unwrap();
    assert_eq!(history.statements, vec![recorded]);
}

/// Removing a body empties the request of the attempt whose statement named it, since that holds
/// the body by its bytes (ADR 0115, "a removed body cannot be guessed from it"): the same request
/// under that id is refused and makes no new statement, while an attempt whose body is kept still
/// gets its first outcome.
pub async fn a_removed_body_takes_the_request_of_its_statement_with_it<H: LedgerHarness>() {
    let harness = H::start().await;
    let ledger = harness.ledger();
    let change = open(&*ledger).await;
    let sent = |n: u16, salt: u8, text: &[u8]| {
        let body = Body::new([salt; 32], text.to_vec());
        let mut statement = approval(n, change, About::Change(change));
        statement.body = Some(body.digest());
        (statement, vec![body])
    };
    let removed = Attempt {
        principal: id(1),
        id: id(104),
    };
    let kept = Attempt {
        principal: id(1),
        id: id(105),
    };
    let (first, bodies) = sent(80, 1, b"Mine to take back.");
    let body = bodies[0].digest();
    let said = ledger
        .add_statement(Some(removed), first, bodies)
        .await
        .unwrap();
    let (other, bodies) = sent(81, 2, b"Looks right.");
    let other_said = ledger
        .add_statement(Some(kept), other, bodies)
        .await
        .unwrap();
    ledger
        .remove_body(NewRemoval {
            header: header(82),
            of: body,
            reason: Reason::Personal,
        })
        .await
        .unwrap();

    let (again, bodies) = sent(83, 3, b"Mine to take back.");
    assert_eq!(
        ledger.add_statement(Some(removed), again, bodies).await,
        Err(LedgerError::AttemptReused)
    );
    // The control: the attempt whose body is kept is answered as before.
    let (other_again, bodies) = sent(84, 4, b"Looks right.");
    assert_eq!(
        ledger.add_statement(Some(kept), other_again, bodies).await,
        Ok(other_said.clone())
    );
    let history = ledger.change(REPOSITORY, change).await.unwrap().unwrap();
    assert_eq!(history.statements, vec![said, other_said]);
}

/// A scope whose element is not UTF-8 is kept byte for byte, so the record read back gives the
/// digest it was written with.
pub async fn a_scope_that_is_not_utf8_is_kept_as_it_came<H: LedgerHarness>() {
    let harness = H::start().await;
    let ledger = harness.ledger();
    let mut change = NewChange {
        header: header(0),
        owner: id(1),
    };
    change.header.who.scope =
        BTreeSet::from([Text::from("repo:read"), Text::new(b"\xffwrite".to_vec())]);
    let recorded = ledger.open_change(None, change.clone()).await.unwrap();
    assert_eq!(recorded.record.given, change);
    let history = ledger
        .change(REPOSITORY, recorded.record.change)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        history.change.record.given.header.who.scope,
        change.header.who.scope
    );
    assert!(history.change.holds());
    assert_eq!(history.change.digest, recorded.digest);
}

/// Of moves that make the same ref at once, one makes it and every other is told where it now
/// points.
pub async fn of_moves_that_make_a_ref_at_once_one_makes_it<H: LedgerHarness>() {
    let harness = H::start().await;
    let ledger = harness.ledger();
    // A first write, which takes the term, and reads at once, which open a store's connections,
    // so that the moves below overlap rather than wait for either one by one.
    open(&*ledger).await;
    for read in join_all((0..8).map(|_| ledger.takeovers())).await {
        read.unwrap();
    }
    let answers = join_all((1..=8).map(|after| {
        let ledger = Arc::clone(&ledger);
        async move {
            ledger
                .record_move(None, movement(None, Some(after)), Vec::new())
                .await
        }
    }))
    .await;
    let made: Vec<_> = answers
        .iter()
        .filter_map(|answer| answer.as_ref().ok())
        .collect();
    assert_eq!(made.len(), 1, "{answers:?}");
    let current = made[0].record.given.after;
    assert_eq!(made[0].record.position, Count::ONE);
    for answer in &answers {
        if answer.is_err() {
            assert_eq!(answer, &Err(LedgerError::Moved { current }));
        }
    }
}

/// An attempt refused for a word is not remembered, so the same id sent again with the word
/// corrected is recorded, and once.
pub async fn an_attempt_refused_for_a_word_is_recorded_when_sent_again_corrected<
    H: LedgerHarness,
>() {
    let harness = H::start().await;
    let ledger = harness.ledger();
    let change = open(&*ledger).await;
    let attempt = Attempt {
        principal: id(1),
        id: id(103),
    };
    let mut statement = approval(42, change, About::Change(change));
    statement.content.conclusion = Some("passed".parse().unwrap());
    assert_eq!(
        ledger
            .add_statement(Some(attempt), statement.clone(), Vec::new())
            .await,
        Err(unlisted("conclusion", "passed"))
    );
    statement.content.conclusion = Some("yes".parse().unwrap());
    let recorded = ledger
        .add_statement(Some(attempt), statement.clone(), Vec::new())
        .await
        .unwrap();
    assert_eq!(recorded.record.given, statement);
    assert_eq!(
        ledger
            .add_statement(Some(attempt), statement, Vec::new())
            .await,
        Ok(recorded.clone())
    );
    let history = ledger.change(REPOSITORY, change).await.unwrap().unwrap();
    assert_eq!(history.statements, vec![recorded]);
}

/// An attempt that did nothing is not remembered, so the same id is judged afresh.
pub async fn an_attempt_that_did_nothing_is_judged_afresh<H: LedgerHarness>() {
    let harness = H::start().await;
    let ledger = harness.ledger();
    ledger
        .record_move(None, movement(None, Some(1)), Vec::new())
        .await
        .unwrap();
    let attempt = Attempt {
        principal: id(1),
        id: id(102),
    };
    assert_eq!(
        ledger
            .record_move(Some(attempt), movement(Some(5), Some(2)), Vec::new())
            .await,
        Err(LedgerError::Moved {
            current: Some(commit(1)),
        })
    );
    let moved = ledger
        .record_move(Some(attempt), movement(Some(1), Some(2)), Vec::new())
        .await
        .unwrap();
    assert_eq!(moved.record.position, count(2));
    assert_eq!(
        ledger
            .record_move(Some(attempt), movement(Some(1), Some(2)), Vec::new())
            .await,
        Ok(moved)
    );
    assert_eq!(
        ledger
            .moves(REPOSITORY, &Text::from("main"), Count::ZERO)
            .await
            .unwrap()
            .len(),
        2
    );
}

/// A repeat without an attempt id is a new statement, never dropped silently; a statement's id is
/// its own.
pub async fn a_repeat_without_an_attempt_id_is_a_new_statement<H: LedgerHarness>() {
    let harness = H::start().await;
    let ledger = harness.ledger();
    let change = open(&*ledger).await;
    ledger
        .add_statement(
            None,
            approval(50, change, About::Change(change)),
            Vec::new(),
        )
        .await
        .unwrap();
    ledger
        .add_statement(
            None,
            approval(51, change, About::Change(change)),
            Vec::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        ledger
            .add_statement(
                None,
                approval(51, change, About::Change(change)),
                Vec::new()
            )
            .await,
        Err(LedgerError::Taken)
    );

    // A withdrawal names a statement of the change, and takes it out of force.
    let mut withdrawal = approval(52, change, About::Statement(id(50)));
    withdrawal.kind = Kind::Withdraw;
    withdrawal.content = Content::default();
    ledger
        .add_statement(None, withdrawal.clone(), Vec::new())
        .await
        .unwrap();
    withdrawal.id = id(53);
    withdrawal.about = About::Statement(id(999));
    assert_eq!(
        ledger.add_statement(None, withdrawal, Vec::new()).await,
        Err(LedgerError::NoSuchStatement)
    );
    let history = ledger.change(REPOSITORY, change).await.unwrap().unwrap();
    assert_eq!(history.statements.len(), 3);
    let records: Vec<_> = history.statements.iter().map(|kept| &kept.record).collect();
    assert_eq!(in_force(records), [id(51), id(52)].into_iter().collect());
}

/// The operator's command raises the term, records the takeover, and later records carry it.
pub async fn the_operator_raises_the_term<H: LedgerHarness>() {
    let harness = H::start().await;
    let ledger = harness.ledger();
    let before = open(&*ledger).await;
    let takeover = ledger
        .raise_term(NewTakeover {
            at: header(1).at,
            who: Some(Who::principal(id(3))),
            cause: "command".parse().unwrap(),
        })
        .await
        .unwrap();
    assert_eq!(
        (takeover.record.term, takeover.record.before),
        (count(2), Count::ONE)
    );
    assert!(takeover.holds());
    assert_eq!(ledger.takeovers().await.unwrap(), vec![takeover]);

    let after = ledger
        .open_change(
            None,
            NewChange {
                header: header(2),
                owner: id(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(after.record.term, count(2));
    let history = ledger.change(REPOSITORY, before).await.unwrap().unwrap();
    assert_eq!(history.change.record.term, Count::ONE);
}

/// A work session keeps who vouches for each field, and its id is its own.
pub async fn a_session_keeps_who_vouches_for_each_field<H: LedgerHarness>() {
    let harness = H::start().await;
    let ledger = harness.ledger();
    let server = Spelled::Known(VouchedBy::Server);
    let agent = Spelled::Known(VouchedBy::Agent);
    let session = NewSession {
        header: header(0),
        id: id(60),
        asked_by: Some(Vouched {
            value: id(1),
            vouched_by: server.clone(),
        }),
        steered_by: Some(Vouched {
            value: BTreeSet::from([id(1), id(2)]),
            vouched_by: server.clone(),
        }),
        parent: None,
        model: Some(Vouched {
            value: Text::new(b"model-\xff".to_vec()),
            vouched_by: agent.clone(),
        }),
        model_version: None,
        tool: Some(Vouched {
            value: Text::from("ch"),
            vouched_by: agent,
        }),
        tool_version: None,
        sources: Some(Vouched {
            value: BTreeSet::from([commit(1), commit(2)]),
            vouched_by: server,
        }),
    };
    let recorded = ledger.record_session(None, session.clone()).await.unwrap();
    assert!(recorded.holds());
    assert_eq!(
        ledger.session(REPOSITORY, id(60)).await.unwrap(),
        Some(recorded)
    );
    assert_eq!(
        ledger.record_session(None, session).await,
        Err(LedgerError::Taken)
    );
    assert_eq!(ledger.session(REPOSITORY, id(61)).await.unwrap(), None);
}

/// `who` verified by a method this build does not know.
fn verified_by(method: &str) -> Who {
    Who {
        proof: Some(Proof {
            method: method.parse().unwrap(),
            issuer: Text::from("https://id.example.invalid"),
            verified_at: header(0).at,
            signed_in_at: None,
            for_this: false,
        }),
        ..Who::principal(id(1))
    }
}

fn unlisted(field: &'static str, word: &str) -> LedgerError {
    LedgerError::Unlisted(Unlisted::new(field, word))
}

/// A record with a word that is not one of its field's list, or a conclusion its kind does not
/// take, is refused and leaves nothing behind (ADR 0121); the same record with a word of the list
/// is kept. A kind with no list of its own takes no conclusion, and an approval or a check
/// without one is refused.
pub async fn a_word_not_in_its_list_is_refused<H: LedgerHarness>() {
    let harness = H::start().await;
    let ledger = harness.ledger();
    let mut change = NewChange {
        header: header(0),
        owner: id(1),
    };
    change.header.who = verified_by("password");
    assert_eq!(
        ledger.open_change(None, change.clone()).await,
        Err(unlisted("method", "password"))
    );
    change.header.who = verified_by("bearer");
    let change = ledger
        .open_change(None, change)
        .await
        .unwrap()
        .record
        .change;
    assert_eq!(change, Count::ONE);

    let mut stitched = version(change, 1, edits(b"one"));
    stitched.made.how = "stitched".parse().unwrap();
    assert_eq!(
        ledger.add_version(None, stitched.clone()).await,
        Err(unlisted("how", "stitched"))
    );
    let mut approved = approval(10, change, About::Change(change));
    approved.content.conclusion = Some("passed".parse().unwrap());
    assert_eq!(
        ledger
            .add_statement(None, approved.clone(), Vec::new())
            .await,
        Err(unlisted("conclusion", "passed"))
    );
    let mut checked = approval(11, change, About::Change(change));
    checked.kind = Kind::Check;
    assert_eq!(
        ledger
            .add_statement(None, checked.clone(), Vec::new())
            .await,
        Err(unlisted("conclusion", "yes"))
    );
    checked.content.conclusion = Some("not_run".parse().unwrap());
    assert_eq!(
        ledger
            .add_statement(None, checked.clone(), Vec::new())
            .await,
        Err(unlisted("conclusion", "not_run"))
    );
    for kind in [Kind::Approve, Kind::Check] {
        let mut bare = approval(14, change, About::Change(change));
        bare.kind = kind;
        bare.content.conclusion = None;
        assert_eq!(
            ledger.add_statement(None, bare, Vec::new()).await,
            Err(LedgerError::Unlisted(Unlisted::missing("conclusion")))
        );
    }
    let mut requested = approval(13, change, About::Change(change));
    requested.kind = Kind::Request;
    assert_eq!(
        ledger
            .add_statement(None, requested.clone(), Vec::new())
            .await,
        Err(unlisted("conclusion", "yes"))
    );
    let history = ledger.change(REPOSITORY, change).await.unwrap().unwrap();
    assert_eq!((history.versions.len(), history.statements.len()), (0, 0));
    stitched.made.how = "merged".parse().unwrap();
    ledger.add_version(None, stitched).await.unwrap();
    approved.content.conclusion = Some("yes".parse().unwrap());
    ledger
        .add_statement(None, approved, Vec::new())
        .await
        .unwrap();
    checked.content.conclusion = Some("could_not_run".parse().unwrap());
    ledger
        .add_statement(None, checked, Vec::new())
        .await
        .unwrap();
    requested.content.conclusion = None;
    ledger
        .add_statement(None, requested, Vec::new())
        .await
        .unwrap();

    let mut session = NewSession {
        header: header(0),
        id: id(60),
        asked_by: None,
        steered_by: None,
        parent: None,
        model: None,
        model_version: None,
        tool: Some(Vouched {
            value: Text::from("ch"),
            vouched_by: "satellite".parse().unwrap(),
        }),
        tool_version: None,
        sources: None,
    };
    assert_eq!(
        ledger.record_session(None, session.clone()).await,
        Err(unlisted("vouched_by", "satellite"))
    );
    assert_eq!(ledger.session(REPOSITORY, id(60)).await.unwrap(), None);
    if let Some(tool) = &mut session.tool {
        tool.vouched_by = "machine".parse().unwrap();
    }
    ledger.record_session(None, session).await.unwrap();

    let mut carried = movement(None, Some(1));
    carried.carried_by = Some(verified_by("password"));
    assert_eq!(
        ledger.record_move(None, carried.clone(), Vec::new()).await,
        Err(unlisted("method", "password"))
    );
    assert_eq!(
        ledger
            .moves(REPOSITORY, &Text::from("main"), Count::ZERO)
            .await
            .unwrap(),
        Vec::new()
    );
    carried.carried_by = Some(verified_by("bearer"));
    ledger.record_move(None, carried, Vec::new()).await.unwrap();

    let body = Body::new([0x11; 32], b"Looks right.".to_vec());
    let mut kept = approval(12, change, About::Change(change));
    kept.body = Some(body.digest());
    ledger
        .add_statement(None, kept, vec![body.clone()])
        .await
        .unwrap();
    let mut removal = NewRemoval {
        header: header(3),
        of: body.digest(),
        reason: Reason::Secret,
    };
    removal.header.who = verified_by("password");
    assert_eq!(
        ledger.remove_body(removal.clone()).await,
        Err(unlisted("method", "password"))
    );
    assert_eq!(
        ledger.body(REPOSITORY, body.digest()).await.unwrap(),
        Some(BodyState::Kept(body))
    );
    removal.header.who = verified_by("bearer");
    ledger.remove_body(removal).await.unwrap();

    let mut takeover = NewTakeover {
        at: header(4).at,
        who: Some(Who::principal(id(3))),
        cause: "boredom".parse().unwrap(),
    };
    assert_eq!(
        ledger.raise_term(takeover.clone()).await,
        Err(unlisted("cause", "boredom"))
    );
    assert_eq!(ledger.takeovers().await.unwrap(), Vec::new());
    takeover.cause = "command".parse().unwrap();
    ledger.raise_term(takeover).await.unwrap();
}

fn record_digest(byte: u8) -> RecordDigest {
    RecordDigest::from_bytes([byte; 32])
}

/// A move's lists, given in any order and with an element twice, are kept each once in their
/// order, and the move read back has the digest it was written with (ADR 0121).
pub async fn a_moves_lists_are_kept_each_once_in_their_order<H: LedgerHarness>() {
    let harness = H::start().await;
    let ledger = harness.ledger();
    let at = |change, version| VersionRef {
        change: count(change),
        version: count(version),
    };
    let mut given = movement(None, Some(1));
    given.arrived = BTreeSet::from([at(10, 1), at(9, 2), at(9, 1), at(10, 1)]);
    given.left = BTreeSet::from([at(3, 1)]);
    given.filled = BTreeMap::from([
        (
            Text::from("review"),
            BTreeSet::from([record_digest(2), record_digest(1), record_digest(2)]),
        ),
        (Text::from("check"), BTreeSet::from([record_digest(3)])),
    ]);
    given.generations = BTreeSet::from([
        ChangeGeneration {
            change: count(10),
            generation: count(5),
        },
        ChangeGeneration {
            change: count(9),
            generation: count(3),
        },
    ]);
    given.edits_read = BTreeSet::from([
        EditsRead {
            edits: edits(b"two").unwrap(),
            count: count(1),
        },
        EditsRead {
            edits: edits(b"one").unwrap(),
            count: count(4),
        },
    ]);
    given.refs = BTreeSet::from([
        RefPosition {
            reference: Text::from("rules"),
            position: count(10),
        },
        RefPosition {
            reference: Text::new(b"last-\xffgreen".to_vec()),
            position: count(7),
        },
        RefPosition {
            reference: Text::from("rules"),
            position: count(9),
        },
    ]);
    given.header.who.scope = BTreeSet::from([
        Text::from("repo:write"),
        Text::from("repo:read"),
        Text::from("repo:read"),
    ]);
    let recorded = ledger
        .record_move(None, given.clone(), Vec::new())
        .await
        .unwrap();
    assert_eq!(recorded.record.given, given);
    assert_eq!(
        ledger
            .moves(REPOSITORY, &Text::from("main"), Count::ZERO)
            .await
            .unwrap(),
        vec![recorded]
    );
}
