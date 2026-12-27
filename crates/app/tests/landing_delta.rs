//! A landing whose base or `main` cannot be read: a base the log lacks is not on `main`, and a
//! `main` that is not stored is a failure.

#[cfg(test)]
pub mod common;

use std::collections::BTreeMap;

use app::domain::ledger::changeset::Change;
use app::domain::store::address::Address;
use app::domain::workspaces::draft::{DraftId, Edit};
use app::port::driven::index::derived_data::DerivedDataError;
use app::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use app::port::driven::workspaces::draft_store::DraftStore;
use app::port::driving::workspaces::source_control::{LandError, SourceControlError};
use common::Harness;
use test_support::contract::{Deployment, Repo, draft};

/// Lands a draft of `ada`'s opened on `base`, which deletes `a`, on the repository's `main`.
#[cfg(test)]
async fn land_on(repo: &Repo<'_, Harness>, base: Option<Address>) -> LandError {
    let ada = repo.harness.caller("ada").await;
    let id = DraftId {
        principal: ada.principal().id(),
        name: draft("late"),
    };
    let drafts = &repo.harness.drafts;
    let opened = drafts.open(repo.id, &id, base, None).await.unwrap();
    let edits = BTreeMap::from([("a".parse().unwrap(), Edit::Record(Change::Deletion))]);
    drafts
        .record(repo.id, &id, opened.instance, opened.version, edits)
        .await
        .unwrap();
    match repo.land(&ada, &id.name, "land").await {
        Err(SourceControlError::Land(error)) => error,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_base_the_log_lacks_is_not_on_main() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("seed"), &[("a", "1\n")]).await;
    repo.land(&ada, &draft("seed"), "seed").await.unwrap();

    let refused = land_on(&repo, Some(Address::of(b"absent base"))).await;

    assert_eq!(refused, LandError::BaseNotOnMain);
}

#[tokio::test]
async fn a_main_that_is_not_stored_is_a_failure() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let ghost = Address::of(b"absent head");
    harness
        .log
        .compare_and_swap(repo.id, Ref::Main, None, ghost)
        .await
        .unwrap();

    let refused = land_on(&repo, None).await;

    assert_eq!(
        refused,
        LandError::Derived(DerivedDataError::NotFound(ghost))
    );
}
