//! Schema `login` and its migration history, apart from the core's.

#[cfg(test)]
pub mod common;

use common::TestDatabase;

#[tokio::test]
async fn migrating_creates_schema_login_with_a_history_of_its_own() {
    let database = TestDatabase::new().await;
    let connected = database.connect().await;
    assert_eq!(connected.schema_is_current().await, Ok(false));

    connected.migrate().await.unwrap();
    assert_eq!(connected.schema_is_current().await, Ok(true));
    database
        .run(
            "do $$ begin \
               if to_regclass('login.grants') is null \
                 or to_regclass('login._sqlx_migrations') is null then \
                 raise exception 'schema login is incomplete'; \
               end if; \
               if to_regclass('public._sqlx_migrations') is not null \
                 or to_regclass('public.grants') is not null then \
                 raise exception 'something was created outside schema login'; \
               end if; \
             end $$",
        )
        .await;

    connected.migrate().await.unwrap();
    assert_eq!(connected.schema_is_current().await, Ok(true));
}

#[tokio::test]
async fn a_schema_short_of_the_latest_migration_is_not_current() {
    let database = TestDatabase::new().await;
    let connected = database.connect().await;
    connected.migrate().await.unwrap();
    assert_eq!(connected.schema_is_current().await, Ok(true));

    database
        .run(
            "update login._sqlx_migrations set version = version - 1 \
             where version = (select max(version) from login._sqlx_migrations)",
        )
        .await;

    assert_eq!(connected.schema_is_current().await, Ok(false));
}

#[tokio::test]
async fn a_schema_with_a_newer_migration_is_current() {
    let database = TestDatabase::new().await;
    let connected = database.connect().await;
    connected.migrate().await.unwrap();

    database
        .run(
            "insert into login._sqlx_migrations \
             (version, description, success, checksum, execution_time) \
             values (9999999, 'newer', true, ''::bytea, 0)",
        )
        .await;

    assert_eq!(connected.schema_is_current().await, Ok(true));
}

#[tokio::test]
async fn the_core_history_of_the_same_database_is_left_alone() {
    let database = TestDatabase::new().await;
    database
        .run(
            "create table _sqlx_migrations (version bigint primary key, description text not null, \
               installed_on timestamptz not null default now(), success boolean not null, \
               checksum bytea not null, execution_time bigint not null); \
             insert into _sqlx_migrations (version, description, success, checksum, execution_time) \
               values (1, 'core', true, ''::bytea, 0)",
        )
        .await;
    let connected = database.connect().await;

    connected.migrate().await.unwrap();

    assert_eq!(connected.schema_is_current().await, Ok(true));
    database
        .run(
            "do $$ begin \
               if (select count(*) from public._sqlx_migrations) <> 1 then \
                 raise exception 'the core history changed'; \
               end if; \
             end $$",
        )
        .await;
}
