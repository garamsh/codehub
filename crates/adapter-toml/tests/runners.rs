//! Registering runners and what a runner may claim, with the check definitions read from TOML.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::runners;

#[tokio::test]
async fn an_administrator_registers_lists_and_removes_a_runner() {
    runners::an_administrator_registers_lists_and_removes_a_runner::<Harness>().await;
}

#[tokio::test]
async fn each_registration_gets_its_own_identifier() {
    runners::each_registration_gets_its_own_identifier::<Harness>().await;
}

#[tokio::test]
async fn a_caller_who_does_not_administer_may_not_manage_runners() {
    runners::a_caller_who_does_not_administer_may_not_manage_runners::<Harness>().await;
}

#[tokio::test]
async fn an_unregistered_principal_is_refused() {
    runners::an_unregistered_principal_is_refused::<Harness>().await;
}

#[tokio::test]
async fn a_runner_claims_only_jobs_whose_labels_it_offers() {
    runners::a_runner_claims_only_jobs_whose_labels_it_offers::<Harness>().await;
}

#[tokio::test]
async fn a_claimed_job_is_not_offered_to_another_runner() {
    runners::a_claimed_job_is_not_offered_to_another_runner::<Harness>().await;
}

#[tokio::test]
async fn a_runner_claims_only_jobs_within_its_scope() {
    runners::a_runner_claims_only_jobs_within_its_scope::<Harness>().await;
}

#[tokio::test]
async fn a_claim_lists_the_files_of_the_changeset() {
    runners::a_claim_lists_the_files_of_the_changeset::<Harness>().await;
}

#[tokio::test]
async fn an_administrator_manages_pools() {
    runners::an_administrator_manages_pools::<Harness>().await;
}

#[tokio::test]
async fn a_pool_routes_by_kind_repository_and_isolation() {
    runners::a_pool_routes_by_kind_repository_and_isolation::<Harness>().await;
}

#[tokio::test]
async fn a_caller_who_does_not_administer_may_not_manage_pools() {
    runners::a_caller_who_does_not_administer_may_not_manage_pools::<Harness>().await;
}

#[tokio::test]
async fn a_claim_follows_a_pool_changed_since_its_registrations_were_read() {
    runners::a_claim_follows_a_pool_changed_since_its_registrations_were_read::<Harness>().await;
}

#[tokio::test]
async fn an_instance_is_listed_with_the_jobs_it_holds_until_it_releases_them() {
    runners::an_instance_is_listed_with_the_jobs_it_holds_until_it_releases_them::<Harness>().await;
}

#[tokio::test]
async fn a_released_job_waits_while_the_job_behind_it_is_claimed() {
    runners::a_released_job_waits_while_the_job_behind_it_is_claimed::<Harness>().await;
}
