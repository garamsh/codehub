//! The ledger's records through the in-memory adapter: the contract scenarios, and a promotion of
//! the database.

use std::sync::Arc;

use adapter_memory::MemoryLedger;
use ledger::domain::field::{Count, Id, Time};
use ledger::domain::record::{Header, NewChange};
use ledger::domain::who::Who;
use ledger::port::driven::ledger::Ledger;
use test_support::contract::ledger::{self as contract, LedgerHarness};

/// An in-memory ledger of its own.
#[cfg(test)]
struct Memory(Arc<MemoryLedger>);

#[cfg(test)]
impl LedgerHarness for Memory {
    async fn start() -> Self {
        Self(Arc::new(MemoryLedger::new()))
    }

    fn ledger(&self) -> Arc<dyn Ledger> {
        self.0.clone()
    }
}

#[tokio::test]
async fn a_word_not_in_its_list_is_refused() {
    contract::a_word_not_in_its_list_is_refused::<Memory>().await;
}

#[tokio::test]
async fn a_moves_lists_are_kept_each_once_in_their_order() {
    contract::a_moves_lists_are_kept_each_once_in_their_order::<Memory>().await;
}

#[tokio::test]
async fn what_is_added_to_a_change_raises_its_generation_in_order() {
    contract::what_is_added_to_a_change_raises_its_generation_in_order::<Memory>().await;
}

#[tokio::test]
async fn the_same_edits_have_one_row_that_keeps_the_first() {
    contract::the_same_edits_have_one_row_that_keeps_the_first::<Memory>().await;
}

#[tokio::test]
async fn a_ref_moves_from_where_it_was_expected_without_gaps() {
    contract::a_ref_moves_from_where_it_was_expected_without_gaps::<Memory>().await;
}

#[tokio::test]
async fn a_removed_body_leaves_the_digest_valid() {
    contract::a_removed_body_leaves_the_digest_valid::<Memory>().await;
}

#[tokio::test]
async fn a_repeated_attempt_waits_for_the_first_and_gets_its_outcome() {
    contract::a_repeated_attempt_waits_for_the_first_and_gets_its_outcome::<Memory>().await;
}

#[tokio::test]
async fn an_attempt_id_with_other_content_is_refused() {
    contract::an_attempt_id_with_other_content_is_refused::<Memory>().await;
}

#[tokio::test]
async fn a_request_sent_again_gets_the_first_outcome_whatever_the_server_filled_in() {
    contract::a_request_sent_again_gets_the_first_outcome_whatever_the_server_filled_in::<Memory>()
        .await;
}

#[tokio::test]
async fn a_removed_body_takes_the_request_of_its_statement_with_it() {
    contract::a_removed_body_takes_the_request_of_its_statement_with_it::<Memory>().await;
}

#[tokio::test]
async fn a_scope_that_is_not_utf8_is_kept_as_it_came() {
    contract::a_scope_that_is_not_utf8_is_kept_as_it_came::<Memory>().await;
}

#[tokio::test]
async fn of_moves_that_make_a_ref_at_once_one_makes_it() {
    contract::of_moves_that_make_a_ref_at_once_one_makes_it::<Memory>().await;
}

#[tokio::test]
async fn an_attempt_refused_for_a_word_is_recorded_when_sent_again_corrected() {
    contract::an_attempt_refused_for_a_word_is_recorded_when_sent_again_corrected::<Memory>().await;
}

#[tokio::test]
async fn an_attempt_that_did_nothing_is_judged_afresh() {
    contract::an_attempt_that_did_nothing_is_judged_afresh::<Memory>().await;
}

#[tokio::test]
async fn a_repeat_without_an_attempt_id_is_a_new_statement() {
    contract::a_repeat_without_an_attempt_id_is_a_new_statement::<Memory>().await;
}

#[tokio::test]
async fn the_operator_raises_the_term() {
    contract::the_operator_raises_the_term::<Memory>().await;
}

#[tokio::test]
async fn a_session_keeps_who_vouches_for_each_field() {
    contract::a_session_keeps_who_vouches_for_each_field::<Memory>().await;
}

#[tokio::test]
async fn a_promoted_database_raises_the_term_before_its_first_write() {
    let ledger = MemoryLedger::new();
    let principal: Id = "01890a5d-ac96-774b-bcce-b302099a8057".parse().unwrap();
    let change = |at: i64| NewChange {
        header: Header {
            repository: Count::ONE,
            at: Time::from_unix_micros(at).unwrap(),
            who: Who::principal(principal),
        },
        owner: principal,
    };
    let before = ledger.open_change(None, change(1)).await.unwrap();
    assert_eq!(before.record.term, Count::ONE);
    assert_eq!(ledger.takeovers().await.unwrap(), Vec::new());

    ledger.promote();
    let after = ledger.open_change(None, change(2)).await.unwrap();
    let takeovers = ledger.takeovers().await.unwrap();
    assert_eq!(after.record.term, Count::new(2).unwrap());
    assert_eq!(takeovers.len(), 1);
    assert_eq!(
        (takeovers[0].record.term, takeovers[0].record.before),
        (Count::new(2).unwrap(), Count::ONE)
    );
    assert_eq!(takeovers[0].record.given.at, after.record.given.header.at);

    // The next write on the same timeline takes over nothing.
    ledger.open_change(None, change(3)).await.unwrap();
    assert_eq!(ledger.takeovers().await.unwrap().len(), 1);
}
