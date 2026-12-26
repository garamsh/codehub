//! The owed-checks entry (ADR 0076) in PostgreSQL: it commits with the swap of `main` that writes
//! it, or neither does.

#[cfg(test)]
pub mod common;

use std::collections::BTreeMap;

use app::domain::checks::check::CheckDefinition;
use app::domain::checks::job::NewJob;
use app::domain::ledger::changeset::Changeset;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::path::Prefix;
use app::port::driven::checks::check_definitions::CheckDefinitions;
use app::port::driven::checks::check_planning::CheckPlanning;
use app::port::driven::checks::owed_checks::{OwedCheck, OwedChecks};
use app::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use common::Harness;
use sqlx::{Connection, PgConnection};
use test_support::contract::Deployment;

/// A time by which every entry written here is due.
const LATER: i64 = 4_000_000_000;

/// A repository and two changesets appended to its log, the second a child of the first.
#[cfg(test)]
async fn two_changesets(harness: &Harness) -> (RepositoryId, Address, Address) {
    let ada = harness.caller("ada").await;
    let repository = harness.repository(&ada, "acme").await.id;
    let changeset = |parent: Option<Address>| Changeset {
        parents: parent.into_iter().collect(),
        author: "ada".to_owned(),
        timestamp: 0,
        message: "change".to_owned(),
        changes: BTreeMap::new(),
    };
    let first = harness
        .log
        .append(repository, changeset(None))
        .await
        .unwrap();
    let second = harness
        .log
        .append(repository, changeset(Some(first)))
        .await
        .unwrap();
    (repository, first, second)
}

#[cfg(test)]
async fn claimed(harness: &Harness) -> Option<OwedCheck> {
    let entry = harness.owed.claim(LATER, LATER, 60).await.unwrap();
    if let Some(entry) = entry {
        harness.owed.delete(entry).await.unwrap();
    }
    entry
}

#[tokio::test]
async fn a_swap_of_main_writes_its_entry_and_a_lost_one_writes_none() {
    let harness = Harness::new().await;
    let (repository, first, second) = two_changesets(&harness).await;

    harness
        .log
        .compare_and_swap(repository, Ref::Main, None, first)
        .await
        .unwrap();
    let lost = harness
        .log
        .compare_and_swap(repository, Ref::Main, None, second)
        .await;

    assert!(
        matches!(lost, Err(ChangesetLogError::RefMoved { .. })),
        "{lost:?}"
    );
    let entry = claimed(&harness).await.unwrap();
    assert_eq!((entry.repository, entry.changeset), (repository, first));
    assert!(claimed(&harness).await.is_none());
}

#[tokio::test]
async fn a_swap_whose_entry_cannot_be_written_does_not_move_main() {
    let harness = Harness::new().await;
    let (repository, first, _) = two_changesets(&harness).await;
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    sqlx::raw_sql(
        "create function refuse() returns trigger language plpgsql \
         as $$ begin raise exception 'refused'; end $$; \
         create trigger refuse before insert on owed_checks \
         for each row execute function refuse()",
    )
    .execute(&mut connection)
    .await
    .unwrap();

    let swapped = harness
        .log
        .compare_and_swap(repository, Ref::Main, None, first)
        .await;

    assert!(swapped.is_err());
    assert_eq!(
        harness.log.read_ref(repository, Ref::Main).await.unwrap(),
        None
    );
    assert!(claimed(&harness).await.is_none());
}

#[tokio::test]
async fn the_migration_keeps_one_job_of_a_check_queued_twice_the_one_holding_the_revert() {
    let harness = Harness::new().await;
    let (repository, first, _) = two_changesets(&harness).await;
    let queued = harness
        .planning
        .record_failed(
            NewJob {
                organisation: "acme".parse().unwrap(),
                repository,
                changeset: first,
                check: CheckDefinition::unreadable(&Prefix::whole(), harness.definitions.file()),
            },
            Vec::new(),
        )
        .await
        .unwrap();
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    // As the schema was before the migration, with the check queued a second time and the second
    // job holding the revert reservation.
    sqlx::raw_sql(
        "drop table owed_checks; drop index jobs_check; \
         insert into jobs (organisation, repository, changeset, check_name, command, \
             check_labels, blocking, timeout_seconds, folder, state, output) \
         select organisation, repository, changeset, check_name, command, check_labels, \
             blocking, timeout_seconds, folder, state, output from jobs; \
         insert into revert_reservations (repository, changeset, job) \
         select repository, changeset, max(id) from jobs group by repository, changeset",
    )
    .execute(&mut connection)
    .await
    .unwrap();

    sqlx::raw_sql(include_str!("../migrations/0026_owed_checks.sql"))
        .execute(&mut connection)
        .await
        .unwrap();

    let kept = harness
        .planning
        .of_changeset(repository, first)
        .await
        .unwrap();
    assert_eq!(kept.len(), 1);
    assert_ne!(kept[0].id, queued.id);
}
