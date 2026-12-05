//! Deleting and undeleting, through the PostgreSQL adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::deletion;

#[tokio::test]
async fn a_deleted_repository_is_unknown_and_holds_its_name() {
    deletion::a_deleted_repository_is_unknown_and_holds_its_name::<Harness>().await;
}

#[tokio::test]
async fn deletion_and_undeletion_are_written_to_the_outbox() {
    deletion::deletion_and_undeletion_are_written_to_the_outbox::<Harness>().await;
}

#[tokio::test]
async fn only_an_admin_deletes() {
    deletion::only_an_admin_deletes::<Harness>().await;
}

#[tokio::test]
async fn undeleting_an_organisation_restores_what_was_deleted_with_it() {
    deletion::undeleting_an_organisation_restores_what_was_deleted_with_it::<Harness>().await;
}

#[tokio::test]
async fn deleting_cancels_queued_work_for_good() {
    deletion::deleting_cancels_queued_work_for_good::<Harness>().await;
}
