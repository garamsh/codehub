//! A landing whose base or `main` cannot be read: a base the log lacks is not on `main`, and a
//! `main` that is not stored is a failure.

pub mod common;

use std::collections::BTreeMap;

use app::domain::ledger::changeset::Changeset;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::workspaces::draft::{Draft, Instance};
use app::port::driven::index::derived_data::DerivedDataError;
use app::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use app::port::driving::workspaces::source_control::{LandError, Landing};
use app::use_case::ledger::land::land;
use app::use_case::ledger::landing_attempts::LandingAttempts;
use common::Harness;
use test_support::contract::Deployment;

const REPOSITORY: RepositoryId = RepositoryId::new(1);

/// Lands an empty draft staged on `base` on the repository's `main`.
async fn land_on(harness: &Harness, base: Option<Address>) -> Result<Address, LandError> {
    let staged = Draft {
        instance: Instance::new(0),
        version: 0,
        base,
        description: String::new(),
        recorded_at: 0,
        changes: BTreeMap::new(),
        actor: None,
    };
    let landing = Landing {
        message: "land".to_owned(),
        timestamp: 0,
    };
    land(
        &*harness.objects,
        &*harness.log,
        &*harness.derived,
        &*harness.commits,
        REPOSITORY,
        "ada",
        staged,
        landing,
        LandingAttempts::default(),
    )
    .await
}

/// Appends a changeset with no parent and points `main` at it.
async fn seed_main(harness: &Harness) -> Result<Address, ChangesetLogError> {
    let seed = Changeset {
        parents: Vec::new(),
        author: "ada".to_owned(),
        timestamp: 0,
        message: "seed".to_owned(),
        changes: BTreeMap::new(),
    };
    let id = harness.log.append(REPOSITORY, seed).await?;
    harness
        .log
        .compare_and_swap(REPOSITORY, Ref::Main, None, id)
        .await?;
    Ok(id)
}

#[tokio::test]
async fn a_base_the_log_lacks_is_not_on_main() {
    let harness = Harness::start().await;
    seed_main(&harness).await.unwrap();

    let landed = land_on(&harness, Some(Address::of(b"absent base"))).await;

    assert_eq!(landed, Err(LandError::BaseNotOnMain));
}

#[tokio::test]
async fn a_main_that_is_not_stored_is_a_failure() {
    let harness = Harness::start().await;
    let ghost = Address::of(b"absent head");
    harness
        .log
        .compare_and_swap(REPOSITORY, Ref::Main, None, ghost)
        .await
        .unwrap();

    let landed = land_on(&harness, None).await;

    assert_eq!(
        landed,
        Err(LandError::Derived(DerivedDataError::NotFound(ghost)))
    );
}
