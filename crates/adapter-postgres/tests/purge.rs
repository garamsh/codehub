//! The purge's claim and removal against PostgreSQL. The rows it removes are written here as SQL, one
//! for every table that names a repository.

#[cfg(test)]
pub mod common;

use adapter_postgres::{Database, PostgresDirectoryPurge};
use app::domain::name::{OrganisationName, RepositoryName};
use app::domain::repository::RepositoryId;
use app::port::driven::directory_purge::{
    Condemned, DirectoryPurge, DirectoryPurgeError, DueBefore,
};
use app::port::driven::repository_directory::RepositoryDirectory;
use common::Harness;
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection};

const LATER: i64 = i64::MAX / 2;
const LEASE: i64 = 300;
const NOW: i64 = 1_000;

#[cfg(test)]
async fn hidden_import(harness: &Harness) -> (OrganisationName, RepositoryName, RepositoryId) {
    let organisation: OrganisationName = "acme".parse().unwrap();
    let name: RepositoryName = "api".parse().unwrap();
    harness
        .directory
        .create_organisation(&organisation)
        .await
        .unwrap();
    let id = harness
        .directory
        .create_hidden_repository(&organisation, &name)
        .await
        .unwrap();
    (organisation, name, id)
}

#[cfg(test)]
async fn purge(harness: &Harness) -> PostgresDirectoryPurge {
    PostgresDirectoryPurge::new(&Database::connect(&harness.url(), 2).await.unwrap())
}

#[tokio::test]
async fn only_an_abandoned_import_is_claimed_and_the_claim_ends_it() {
    let harness = Harness::new().await;
    let (organisation, name, id) = hidden_import(&harness).await;
    let purge = purge(&harness).await;
    let fresh = DueBefore {
        deletion: 0,
        import_progress: 0,
    };
    let abandoned = DueBefore {
        deletion: 0,
        import_progress: LATER,
    };

    assert_eq!(purge.claim(fresh, NOW, LEASE).await.unwrap(), None);
    let claimed = purge.claim(abandoned, NOW, LEASE).await.unwrap();

    assert_eq!(
        claimed,
        Some(Condemned::Repository {
            repository: id,
            organisation,
            name,
        })
    );
    assert!(harness.directory.record_import_progress(id).await.is_err());
    assert!(harness.directory.reveal_repository(id).await.is_err());
}

#[tokio::test]
async fn removing_a_claimed_import_frees_its_name() {
    let harness = Harness::new().await;
    let (organisation, name, id) = hidden_import(&harness).await;
    let purge = purge(&harness).await;
    let abandoned = DueBefore {
        deletion: 0,
        import_progress: LATER,
    };
    purge.claim(abandoned, NOW, LEASE).await.unwrap();

    while purge.remove_rows(id).await.unwrap() > 0 {}
    purge.remove_repository(id).await.unwrap();

    harness
        .directory
        .create_hidden_repository(&organisation, &name)
        .await
        .unwrap();
}

/// A row in every table that names the repository `id` of `acme`, `$r` standing for the id. The
/// refs are `main` and a proposal's.
const ROWS: &str = "
    insert into changesets (repository, id, encoding) values ($r, $h, '');
    insert into changeset_skips (repository, changeset, depth) values ($r, $h, 0);
    insert into refs (repository, name, target)
        values ($r, 'main', $h), ($r, 'proposals/1', $h);
    insert into folder_refs (repository, folder, target) values ($r, 'svc', $h);
    insert into release_refs (repository, name, target) values ($r, 'v1', $h);
    insert into trees (repository, address, encoding) values ($r, $h, '');
    insert into tree_roots (repository, changeset, root) values ($r, $h, $h);
    insert into file_version_nodes (repository, address, encoding) values ($r, $h, '');
    insert into file_version_sets (repository, changeset) values ($r, $h);
    insert into file_version_entries (repository, changeset, path, node)
        values ($r, $h, 'a', $h);
    insert into blames (repository, node, origins, lines) values ($r, $h, '{}', '{}');
    insert into owed_checks (repository, changeset, written_at) values ($r, $h, 0);
    insert into cache_refs (repository, folder, cache_path, tree, changeset)
        values ($r, '', 'c', $h, $h);
    insert into workspace_cache_refs (repository, instance, cache_path, tree)
        values ($r, 1, 'c', $h);
    insert into public_repositories (repository) values ($r);
    insert into team_grants (organisation, team, repository, prefix, access)
        values ('acme', 'crew', $r, '', 'propose');
    insert into grants (organisation, principal, repository, prefix, access)
        select 'acme', principal, $r, '', 'release' from members;
    insert into runner_registrations (organisation, repository, principal, labels)
        select 'acme', $r, principal, '{}' from members;
    with draft as (
        insert into drafts (repository, principal, name) select $r, principal, 'd' from members
        returning id)
    insert into draft_changes (draft, path, kind, content)
        select id, 'big', 'chunked', $h from draft;
    insert into runs (organisation, repository, principal, draft, instance, version, command,
            prefix, add_paths, outputs, labels, timeout_seconds, cache_paths, cache_trees,
            file_paths, file_kinds, file_contents, state)
        select 'acme', $r, principal, 'd', 1, 1, 'true', '', '{}', '{}', '{}', 1, '{}', '{}',
            '{}', '{}', '{}', 'cancelled' from members;
    with job as (
        insert into jobs (organisation, repository, changeset, check_name, command, check_labels,
                blocking, timeout_seconds, state)
            values ('acme', $r, $h, 'c', 'true', '{}', true, 1, 'passed')
        returning id)
    insert into revert_reservations (repository, changeset, job) select $r, $h, id from job;
";

/// The tables that name a repository, each with how many rows it holds for `repository`. A table
/// names one in the column `repository`; what hangs on another of these is counted with it.
#[cfg(test)]
async fn rows_of(connection: &mut PgConnection, repository: RepositoryId) -> Vec<(String, i64)> {
    let tables: Vec<String> = sqlx::query_scalar(
        "select table_name::text from information_schema.columns \
         where table_schema = 'public' and column_name = 'repository' order by table_name",
    )
    .fetch_all(&mut *connection)
    .await
    .unwrap();
    let mut rows = Vec::new();
    for table in tables {
        let count = AssertSqlSafe(format!(
            "select count(*) from {table} where repository = {repository}"
        ));
        let held = sqlx::query_scalar(count).fetch_one(&mut *connection).await;
        rows.push((table, held.unwrap()));
    }
    rows
}

/// `acme` with an admin, a team they are in, and the repositories `api` and `web`, each with
/// [`ROWS`]; `api` was deleted at 0.
#[cfg(test)]
async fn two_full_repositories(harness: &Harness) -> (PgConnection, [RepositoryId; 2]) {
    let organisation: OrganisationName = "acme".parse().unwrap();
    let directory = &harness.directory;
    directory.create_organisation(&organisation).await.unwrap();
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    connection
        .execute(
            "insert into members (organisation, issuer, subject, role)
                values ('acme', 'https://issuer.example', 'admin', 'admin');
             insert into teams (organisation, name) values ('acme', 'crew');
             insert into team_members (organisation, team, principal)
                select 'acme', 'crew', principal from members",
        )
        .await
        .unwrap();
    let mut ids = Vec::new();
    for name in ["api", "web"] {
        let name = name.parse().unwrap();
        let id = directory.create_repository(&organisation, &name).await;
        let id = id.unwrap();
        let rows = ROWS
            .replace("$r", &id.to_string())
            .replace("$h", "decode(repeat('ab', 32), 'hex')");
        connection.execute(AssertSqlSafe(rows)).await.unwrap();
        ids.push(id);
    }
    connection
        .execute("update repositories set deleted_at = 0 where name = 'api'")
        .await
        .unwrap();
    (connection, [ids[0], ids[1]])
}

#[tokio::test]
async fn removes_every_row_of_the_purged_repository_and_none_of_another() {
    let harness = Harness::new().await;
    let (mut connection, [purged, kept]) = two_full_repositories(&harness).await;
    let purge = purge(&harness).await;
    let due = DueBefore {
        deletion: 0,
        import_progress: 0,
    };
    let (before, others) = (
        rows_of(&mut connection, purged).await,
        rows_of(&mut connection, kept).await,
    );
    // A table added without a row in ROWS is not shown to be purged.
    let unseeded: Vec<_> = before.iter().filter(|(_, held)| *held == 0).collect();
    assert_eq!(unseeded, Vec::<&(String, i64)>::new());

    let claimed = purge.claim(due, NOW, LEASE).await.unwrap();
    assert!(
        matches!(claimed, Some(Condemned::Repository { repository, .. }) if repository == purged)
    );
    while purge.remove_rows(purged).await.unwrap() > 0 {}
    let after = rows_of(&mut connection, purged).await;
    purge.remove_repository(purged).await.unwrap();

    // The outbox keeps the deletion until it is delivered.
    let left: Vec<_> = after.iter().filter(|(_, held)| *held > 0).collect();
    assert_eq!(left, [&("directory_outbox".to_owned(), 1)]);
    assert_eq!(rows_of(&mut connection, kept).await, others);
    let drafts: i64 = sqlx::query_scalar("select count(*) from draft_changes")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(drafts, 1);
    assert!(harness.directory.names_of(purged).await.unwrap().is_none());
    assert!(harness.directory.names_of(kept).await.unwrap().is_some());
}

#[tokio::test]
async fn an_organisation_goes_after_its_last_repository_and_leaves_its_principals() {
    let harness = Harness::new().await;
    let (mut connection, ids) = two_full_repositories(&harness).await;
    let purge = purge(&harness).await;
    let organisation: OrganisationName = "acme".parse().unwrap();
    connection
        .execute(
            "update organisations set deleted_at = 0;
             update repositories set deleted_at = 0, deleted_with_organisation = true",
        )
        .await
        .unwrap();
    let due = DueBefore {
        deletion: 0,
        import_progress: 0,
    };

    for id in ids {
        assert!(purge.remove_organisation(&organisation).await.is_err());
        let claimed = purge.claim(due, NOW, LEASE).await.unwrap();
        assert!(
            matches!(claimed, Some(Condemned::Repository { repository, .. }) if repository == id)
        );
        while purge.remove_rows(id).await.unwrap() > 0 {}
        purge.remove_repository(id).await.unwrap();
    }
    let last = purge.claim(due, NOW, LEASE).await.unwrap();
    assert_eq!(last, Some(Condemned::Organisation(organisation.clone())));
    purge.remove_organisation(&organisation).await.unwrap();

    let held: Vec<i64> = sqlx::query_scalar(
        "select count(*) from organisations union all select count(*) from members \
         union all select count(*) from teams union all select count(*) from team_members \
         union all select count(*) from runner_registrations",
    )
    .fetch_all(&mut connection)
    .await
    .unwrap();
    assert_eq!(held, [0; 5]);
    // A principal is a person, who may belong elsewhere.
    let principals: i64 = sqlx::query_scalar("select count(*) from principal_identities")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(principals, 1);
}

#[tokio::test]
async fn a_claim_on_a_repository_removed_since_is_not_renewed() {
    let harness = Harness::new().await;
    hidden_import(&harness).await;
    let purge = purge(&harness).await;
    let abandoned = DueBefore {
        deletion: 0,
        import_progress: LATER,
    };
    let claimed = purge.claim(abandoned, NOW, LEASE).await.unwrap().unwrap();
    // The control: the claim is renewed while its repository is there.
    purge.renew(&claimed, NOW + LEASE).await.unwrap();
    let Condemned::Repository { repository, .. } = &claimed else {
        panic!("{claimed} is no repository");
    };
    purge.remove_repository(*repository).await.unwrap();

    let renewed = purge.renew(&claimed, NOW + LEASE).await;

    assert_eq!(renewed, Err(DirectoryPurgeError::Gone));
}
