//! Uploads and holds (ADR 0113) against PostgreSQL.

#[cfg(test)]
pub mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use adapter_postgres::{Database, PostgresContentHolds};

use app::domain::store::address::Address;
use app::domain::store::upload::UploadId;
use app::port::driven::store::content_holds::ContentHolds;
use common::Harness;
use sqlx::{Connection, PgConnection};
use test_support::contract::Deployment;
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

#[tokio::test]
async fn each_holders_lookups_answer_from_its_own_rows_alone() {
    uploads::each_holders_lookups_answer_from_its_own_rows_alone::<Harness>().await;
}

/// The rows of each of the three tables that other holders have in the repository.
const OTHERS: i64 = 100_000;

/// The index entries and table rows each of the three tables has been read for, by name.
#[cfg(test)]
async fn rows_read(connection: &mut PgConnection) -> BTreeMap<String, i64> {
    let read = "select relname::text, \
                (seq_tup_read + coalesce((select sum(idx_tup_read) from pg_stat_user_indexes i \
                                          where i.relid = t.relid), 0))::bigint \
                from pg_stat_user_tables t \
                where relname in ('content_holds', 'chunked_files', 'upload_grants')";
    sqlx::query_as(read)
        .fetch_all(connection)
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// Waits until no connection named `application` is left: a backend's counts reach the views at
/// the latest as it exits.
#[cfg(test)]
async fn until_gone(connection: &mut PgConnection, application: &str) {
    let left = "select count(*) from pg_stat_activity where application_name = $1";
    tokio::time::timeout(Duration::from_secs(30), async {
        while sqlx::query_scalar::<_, i64>(left)
            .bind(application)
            .fetch_one(&mut *connection)
            .await
            .unwrap()
            > 0
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the connections never closed");
}

#[tokio::test]
async fn a_holders_lookups_read_no_more_as_others_hold_more() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let principal = ada.principal().id().to_string();
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    // Others' rows, in the draft of one principal each, so that only the whole of a holder narrows
    // a lookup to its own.
    let others = [
        "insert into content_holds (repository, principal, draft, job, address, accepted_at) \
         select $1, $2::uuid, 'other-' || n, null, sha256(n::text::bytea), 0 \
         from generate_series(1, $3) n",
        "insert into upload_grants \
         (repository, id, principal, draft, job, address, size, expires_at) \
         select $1, substring(sha256(n::text::bytea) for 16), $2::uuid, 'other-' || n, null, \
                sha256(n::text::bytea), 0, 0 from generate_series(1, $3) n",
        "insert into chunked_files \
         (repository, id, principal, draft, job, list, chunks, size, registered_at) \
         select $1, substring(sha256(n::text::bytea) for 16), $2::uuid, 'other-' || n, null, \
                sha256(n::text::bytea), ''::bytea, 0, 0 from generate_series(1, $3) n",
    ];
    for statement in others {
        sqlx::query(statement)
            .bind(i64::try_from(repo.id.value()).unwrap())
            .bind(&principal)
            .bind(OTHERS)
            .execute(&mut connection)
            .await
            .unwrap();
    }
    sqlx::raw_sql("analyze content_holds, upload_grants, chunked_files")
        .execute(&mut connection)
        .await
        .unwrap();
    // The seeding's own counts reach the views as its connection exits, before they are read.
    drop(connection);
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    let before = rows_read(&mut connection).await;

    // The lookups run on connections of their own, closed once they have answered.
    let url = format!("{}?application_name=lookups", harness.url());
    let holds = PostgresContentHolds::new(&Database::connect(&url, 1).await.unwrap());
    let held_by = uploads::draft_of(&ada, "work");
    let asked = [Address::of(b"asked")];
    assert!(
        holds
            .held(repo.id, &held_by, &asked)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        holds
            .named(repo.id, &held_by, &asked)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        holds
            .uploads_of(repo.id, &held_by, &asked)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        holds
            .granted(repo.id, &held_by, &[UploadId::from_bytes([0; 16])])
            .await
            .unwrap()
            .is_empty()
    );
    drop(holds);
    until_gone(&mut connection, "lookups").await;

    for (table, rows) in rows_read(&mut connection).await {
        let read = rows - before[&table];
        assert!(read < 100, "{table}: {read} of {OTHERS} read");
    }
}
