//! Migration 0028 over rows that name principals by issuer and subject: each row gets the
//! principal its identity is linked to, a new UUIDv7 per identity, and the previous version's
//! writes and the new version's keep both forms in step afterwards (ADR 0091).

use std::collections::BTreeSet;

use app::domain::organisation::principal::PrincipalId;
use sqlx::{Connection, PgConnection};
use test_support::TestDatabase;

/// The migrations before 0028, in order.
#[cfg(test)]
const BEFORE: [&str; 25] = [
    include_str!("../migrations/0001_initial.sql"),
    include_str!("../migrations/0002_grant_repository_organisation.sql"),
    include_str!("../migrations/0003_runners_and_jobs.sql"),
    include_str!("../migrations/0004_revert_reservations.sql"),
    include_str!("../migrations/0005_failed_reverts.sql"),
    include_str!("../migrations/0006_directory_outbox.sql"),
    include_str!("../migrations/0007_draft_description.sql"),
    include_str!("../migrations/0008_job_check_folder_and_wiring.sql"),
    include_str!("../migrations/0009_job_key_and_waiting.sql"),
    include_str!("../migrations/0010_cache_refs.sql"),
    include_str!("../migrations/0011_run_grants.sql"),
    include_str!("../migrations/0012_draft_version.sql"),
    include_str!("../migrations/0013_workspace_cache_refs.sql"),
    include_str!("../migrations/0014_runs.sql"),
    include_str!("../migrations/0015_run_results.sql"),
    include_str!("../migrations/0017_image_grants.sql"),
    include_str!("../migrations/0018_rate_allowance.sql"),
    include_str!("../migrations/0019_changeset_skips.sql"),
    include_str!("../migrations/0020_job_token.sql"),
    include_str!("../migrations/0022_tombstones.sql"),
    include_str!("../migrations/0023_hidden_repository.sql"),
    include_str!("../migrations/0024_folder_refs.sql"),
    include_str!("../migrations/0025_draft_recorded_at.sql"),
    include_str!("../migrations/0026_owed_checks.sql"),
    include_str!("../migrations/0027_blames.sql"),
];

/// Migration 0028, the one under test.
#[cfg(test)]
const PRINCIPAL_IDS: &str = include_str!("../migrations/0028_principal_ids.sql");

/// Every table that names a principal, with the issuer, subject and principal id of each row as
/// text: members, grants, drafts, runner registrations, runs, rate limit buckets, and who deleted
/// a repository.
#[cfg(test)]
const REFERENCES: &str = "\
    select 'members', issuer, subject, principal::text from members \
    union all select 'grants', issuer, subject, principal::text from grants \
    union all select 'drafts', issuer, subject, principal::text from drafts \
    union all select 'runners', issuer, subject, principal::text from runner_registrations \
    union all select 'runs', issuer, subject, principal::text from runs \
    union all select 'rate', issuer, subject, principal::text from rate_allowance \
    union all select 'deleted', deleted_by_issuer, deleted_by_subject, deleted_by::text \
        from repositories where deleted_at is not null";

/// One row of [`REFERENCES`].
#[cfg(test)]
type Reference = (String, String, String, String);

/// A database migrated to just before 0028, holding a row in each table that names a principal:
/// ada and bob, of one issuer, and the runner `bot`.
#[cfg(test)]
async fn before_with_rows(database: &TestDatabase) -> PgConnection {
    let mut connection = PgConnection::connect(&database.url()).await.unwrap();
    for migration in BEFORE {
        sqlx::raw_sql(migration)
            .execute(&mut connection)
            .await
            .unwrap();
    }
    sqlx::raw_sql(
        "insert into organisations (name) values ('acme'); \
         insert into repositories (organisation, name) values ('acme', 'app'), ('acme', 'old'); \
         insert into members (organisation, issuer, subject, role) \
             values ('acme', 'https://id.test', 'ada', 'admin'), \
                    ('acme', 'https://id.test', 'bob', 'member'); \
         insert into grants (organisation, issuer, subject, repository, prefix, access) \
             select 'acme', 'https://id.test', 'bob', id, ''::bytea, 'read' \
             from repositories where name = 'app'; \
         insert into drafts (repository, issuer, subject, name) \
             select id, 'https://id.test', 'bob', 'work' from repositories where name = 'app'; \
         insert into runner_registrations (organisation, issuer, subject, labels) \
             values ('acme', 'https://id.test', 'bot', '{}'); \
         insert into runs (organisation, repository, issuer, subject, draft, instance, version, \
             command, prefix, add_paths, outputs, labels, timeout_seconds, cache_paths, \
             cache_trees, file_paths, file_kinds, file_contents, state) \
             select 'acme', id, 'https://id.test', 'bob', 'work', 1, 0, 'true', ''::bytea, '{}', \
             '{}', '{}', 60, '{}', '{}', '{}', '{}', '{}', 'queued' \
             from repositories where name = 'app'; \
         insert into rate_allowance (issuer, subject, full_at, granted) \
             values ('https://id.test', 'ada', now(), 1); \
         update repositories set deleted_at = 1, deleted_by_issuer = 'https://id.test', \
             deleted_by_subject = 'ada' where name = 'old';",
    )
    .execute(&mut connection)
    .await
    .unwrap();
    connection
}

#[tokio::test]
async fn every_stored_reference_names_the_principal_its_identity_is_linked_to() {
    let database = TestDatabase::new().await;
    let mut connection = before_with_rows(&database).await;

    sqlx::raw_sql(PRINCIPAL_IDS)
        .execute(&mut connection)
        .await
        .unwrap();

    let linked: Vec<(String, String, String)> = sqlx::query_as(
        "select issuer, subject, principal::text from principal_identities order by subject",
    )
    .fetch_all(&mut connection)
    .await
    .unwrap();
    let subjects: Vec<&str> = linked
        .iter()
        .map(|(_, subject, _)| subject.as_str())
        .collect();
    assert_eq!(subjects, ["ada", "bob", "bot"]);
    let ids: BTreeSet<PrincipalId> = linked
        .iter()
        .map(|(_, _, id)| id.parse::<PrincipalId>().unwrap())
        .collect();
    assert_eq!(ids.len(), 3, "each identity has a principal of its own");

    let references: Vec<Reference> = sqlx::query_as(REFERENCES)
        .fetch_all(&mut connection)
        .await
        .unwrap();
    let tables: BTreeSet<&str> = references
        .iter()
        .map(|(table, ..)| table.as_str())
        .collect();
    assert_eq!(
        tables,
        BTreeSet::from([
            "deleted", "drafts", "grants", "members", "rate", "runners", "runs"
        ])
    );
    for (table, issuer, subject, principal) in &references {
        let (_, _, expected) = linked
            .iter()
            .find(|(i, s, _)| i == issuer && s == subject)
            .unwrap();
        assert_eq!(principal, expected, "{table} of {subject}");
    }
}

#[tokio::test]
async fn the_previous_version_and_the_new_one_each_write_one_form_and_get_both() {
    let database = TestDatabase::new().await;
    let mut connection = before_with_rows(&database).await;
    sqlx::raw_sql(PRINCIPAL_IDS)
        .execute(&mut connection)
        .await
        .unwrap();

    // The previous version names carol by her identity alone: she gets a new principal.
    sqlx::raw_sql(
        "insert into members (organisation, issuer, subject, role) \
         values ('acme', 'https://id.test', 'carol', 'member')",
    )
    .execute(&mut connection)
    .await
    .unwrap();
    let (carol,): (String,) =
        sqlx::query_as("select principal::text from principal_identities where subject = 'carol'")
            .fetch_one(&mut connection)
            .await
            .unwrap();
    let member: (String,) =
        sqlx::query_as("select principal::text from members where subject = 'carol'")
            .fetch_one(&mut connection)
            .await
            .unwrap();
    assert_eq!(member.0, carol);
    assert!(carol.parse::<PrincipalId>().is_ok(), "{carol}");

    // The new version names her by her id alone: the row gets her identity, so the previous
    // version reads it.
    sqlx::query(
        "insert into grants (organisation, principal, repository, prefix, access) \
         select 'acme', $1::uuid, id, ''::bytea, 'write' from repositories where name = 'app'",
    )
    .bind(&carol)
    .execute(&mut connection)
    .await
    .unwrap();
    let grant: (String, String) =
        sqlx::query_as("select issuer, subject from grants where access = 'write'")
            .fetch_one(&mut connection)
            .await
            .unwrap();
    assert_eq!(grant, ("https://id.test".to_owned(), "carol".to_owned()));

    // Who deleted a repository follows whichever form was written last, and an undeletion by
    // either clears both.
    sqlx::query("update repositories set deleted_at = 2, deleted_by = $1::uuid where name = 'app'")
        .bind(&carol)
        .execute(&mut connection)
        .await
        .unwrap();
    let deleted: (Option<String>, Option<String>) = sqlx::query_as(
        "select deleted_by_subject, deleted_by::text from repositories where name = 'app'",
    )
    .fetch_one(&mut connection)
    .await
    .unwrap();
    assert_eq!(deleted, (Some("carol".to_owned()), Some(carol.clone())));
    sqlx::raw_sql(
        "update repositories set deleted_at = null, deleted_by_issuer = null, \
         deleted_by_subject = null where name = 'app'",
    )
    .execute(&mut connection)
    .await
    .unwrap();
    let undeleted: (Option<String>, Option<String>) = sqlx::query_as(
        "select deleted_by_subject, deleted_by::text from repositories where name = 'app'",
    )
    .fetch_one(&mut connection)
    .await
    .unwrap();
    assert_eq!(undeleted, (None, None));
}
