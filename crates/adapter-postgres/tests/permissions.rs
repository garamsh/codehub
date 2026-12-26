//! Teams, public repositories and the `propose` action with its proposal refs, through the
//! driving ports.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::permissions;

#[tokio::test]
async fn a_team_grant_reaches_each_member_in_the_team_and_no_one_else() {
    permissions::a_team_grant_reaches_each_member_in_the_team_and_no_one_else::<Harness>().await;
}

#[tokio::test]
async fn a_principal_leaves_its_teams_with_the_organisation() {
    permissions::a_principal_leaves_its_teams_with_the_organisation::<Harness>().await;
}

#[tokio::test]
async fn a_team_takes_only_members_and_only_an_admin_administers_it() {
    permissions::a_team_takes_only_members_and_only_an_admin_administers_it::<Harness>().await;
}

#[tokio::test]
async fn every_principal_reads_a_public_repository_and_writes_none_of_it() {
    permissions::every_principal_reads_a_public_repository_and_writes_none_of_it::<Harness>().await;
}

#[tokio::test]
async fn the_whole_contents_are_read_only_under_the_empty_prefix() {
    permissions::the_whole_contents_are_read_only_under_the_empty_prefix::<Harness>().await;
}

#[tokio::test]
async fn propose_moves_proposal_refs_and_lands_nothing() {
    permissions::propose_moves_proposal_refs_and_lands_nothing::<Harness>().await;
}

#[tokio::test]
async fn a_proposal_ref_moves_by_compare_and_swap() {
    permissions::a_proposal_ref_moves_by_compare_and_swap::<Harness>().await;
}

#[tokio::test]
async fn a_draft_asks_write_alone_where_proposers_do_not_draft() {
    permissions::a_draft_asks_write_alone_where_proposers_do_not_draft::<Harness>().await;
}
