//! Uploads and holds (ADR 0113) against PostgreSQL.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::uploads;

#[tokio::test]
async fn another_holders_upload_and_one_never_granted_are_answered_alike() {
    uploads::another_holders_upload_and_one_never_granted_are_answered_alike::<Harness>().await;
}

#[tokio::test]
async fn two_holders_of_the_same_bytes_each_hold_them_whichever_is_accepted_first() {
    uploads::two_holders_of_the_same_bytes_each_hold_them_whichever_is_accepted_first::<Harness>()
        .await;
}

#[tokio::test]
async fn what_a_holder_holds_is_not_granted_again() {
    uploads::what_a_holder_holds_is_not_granted_again::<Harness>().await;
}

#[tokio::test]
async fn an_acceptance_asked_for_twice_is_answered_alike() {
    uploads::an_acceptance_asked_for_twice_is_answered_alike::<Harness>().await;
}

#[tokio::test]
async fn an_abandoned_upload_is_removed_a_day_after_its_url_expires() {
    uploads::an_abandoned_upload_is_removed_a_day_after_its_url_expires::<Harness>().await;
}

#[tokio::test]
async fn the_holds_of_an_ended_holder_go_a_day_after_they_were_accepted() {
    uploads::the_holds_of_an_ended_holder_go_a_day_after_they_were_accepted::<Harness>().await;
}

#[tokio::test]
async fn a_hold_accepted_again_keeps_the_later_time() {
    uploads::a_hold_accepted_again_keeps_the_later_time::<Harness>().await;
}

#[tokio::test]
async fn a_repositorys_grants_and_holds_are_its_own() {
    uploads::a_repositorys_grants_and_holds_are_its_own::<Harness>().await;
}

#[tokio::test]
async fn a_held_answer_takes_the_hold_anew_so_the_sweep_leaves_it() {
    uploads::a_held_answer_takes_the_hold_anew_so_the_sweep_leaves_it::<Harness>().await;
}

#[tokio::test]
async fn content_larger_than_one_acceptance_takes_is_refused_at_its_grant() {
    uploads::content_larger_than_one_acceptance_takes_is_refused_at_its_grant::<Harness>().await;
}
