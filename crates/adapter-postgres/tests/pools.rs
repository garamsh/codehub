//! The migration that turns existing registrations into pools.

use sqlx::{Connection, PgConnection};
use test_support::TestDatabase;

/// The migration under test.
#[cfg(test)]
const POOLS: &str = include_str!("../migrations/0031_runner_pools.sql");

/// What the migration reads of the schema before it.
#[cfg(test)]
const BEFORE: &str = "create table organisations (name text primary key); \
    create table runner_registrations (id bigint generated always as identity primary key, \
        organisation text not null, repository bigint, issuer text not null, \
        subject text not null, labels text[] not null); \
    create table jobs (id bigint primary key); \
    create table runs (id bigint primary key); \
    insert into organisations values ('acme'); \
    insert into runner_registrations (organisation, repository, issuer, subject, labels) \
    values ('acme', null, 'i', 'wide', '{}'), ('acme', 7, 'i', 'one', '{}');";

/// A registration's subject beside its pool's name, repositories, kinds and isolation.
#[cfg(test)]
type Joined = (String, String, Option<Vec<i64>>, String, String);

#[tokio::test]
async fn existing_registrations_of_both_kinds_join_pools() {
    let database = TestDatabase::new().await;
    let mut connection = PgConnection::connect(&database.url()).await.unwrap();
    for statements in [BEFORE, POOLS] {
        sqlx::raw_sql(statements)
            .execute(&mut connection)
            .await
            .unwrap();
    }
    // An insert as the previous release makes it.
    sqlx::raw_sql(
        "insert into runner_registrations (organisation, repository, issuer, subject, labels) \
         values ('acme', 7, 'i', 'later', '{}')",
    )
    .execute(&mut connection)
    .await
    .unwrap();

    let joined: Vec<Joined> = sqlx::query_as(
        "select r.subject, p.name, p.repositories, p.kinds, p.isolation \
         from runner_registrations r join runner_pools p on p.id = r.pool order by r.id",
    )
    .fetch_all(&mut connection)
    .await
    .unwrap();
    let expected = [
        ("wide", "default", None),
        ("one", "repository-7", Some(vec![7])),
        ("later", "repository-7", Some(vec![7])),
    ]
    .map(|(subject, pool, repositories)| {
        (
            subject.to_owned(),
            pool.to_owned(),
            repositories,
            "both".to_owned(),
            "none".to_owned(),
        )
    });
    assert_eq!(joined, expected);
}
