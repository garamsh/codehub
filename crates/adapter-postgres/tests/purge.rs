//! The purge's claim and removal against PostgreSQL. The rows it removes are written here as SQL, one
//! for every table that names a repository.

#[cfg(test)]
pub mod common;

use adapter_postgres::{Database, PostgresDirectoryPurge};
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::organisation::directory_purge::{
    Claim, Condemned, DirectoryPurge, DirectoryPurgeError, DueBefore,
};
use app::port::driven::organisation::repository_directory::RepositoryDirectory;
use common::Harness;
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection};
use test_support::contract::someone;

const LATER: i64 = i64::MAX / 2;
const LEASE: i64 = 300;
const NOW: i64 = 1_000;

#[cfg(test)]
async fn hidden_import(harness: &Harness) -> (OrganisationName, RepositoryName, RepositoryId) {
    let organisation: OrganisationName = "acme".parse().unwrap();
    let name: RepositoryName = "api".parse().unwrap();
    harness
        .directory
        .create_organisation(&organisation, &someone())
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
        looked: 0,
    };
    let abandoned = DueBefore {
        deletion: 0,
        import_progress: LATER,
        looked: 0,
    };

    assert_eq!(purge.claim(fresh, NOW, LEASE).await.unwrap(), None);
    let claimed = purge.claim(abandoned, NOW, LEASE).await.unwrap();

    assert_eq!(
        claimed.map(|claim| claim.condemned),
        Some(Condemned::Repository {
            repository: id,
            organisation,
            name,
            looked: false,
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
        looked: 0,
    };
    let claimed = purge.claim(abandoned, NOW, LEASE).await.unwrap();
    let token = claimed.unwrap().token;

    while purge.remove_rows(id, token).await.unwrap() > 0 {}
    purge.remove_repository(id, token).await.unwrap();

    let again = harness
        .directory
        .create_hidden_repository(&organisation, &name)
        .await
        .unwrap();
    // The name's next repository is told apart from the purged one by its identifier, which a
    // job identity token's `sub` carries (ADR 0122).
    assert_ne!(again, id);
}

#[tokio::test]
async fn a_repository_looked_at_once_is_claimed_again_only_once_its_second_look_is_due() {
    let harness = Harness::new().await;
    let (organisation, name, id) = hidden_import(&harness).await;
    let purge = purge(&harness).await;
    let due = |looked| DueBefore {
        deletion: 0,
        import_progress: LATER,
        looked,
    };
    let first = purge.claim(due(0), NOW, LEASE).await.unwrap().unwrap();
    assert!(matches!(
        first.condemned,
        Condemned::Repository { looked: false, .. }
    ));

    purge.record_look(id, first.token, NOW).await.unwrap();

    // Its lease is given up, and still it waits for the look to be due.
    assert_eq!(purge.claim(due(NOW - 1), NOW, LEASE).await.unwrap(), None);
    let second = purge.claim(due(NOW), NOW, LEASE).await.unwrap().unwrap();
    assert_eq!(
        second.condemned,
        Condemned::Repository {
            repository: id,
            organisation: organisation.clone(),
            name: name.clone(),
            looked: true,
        }
    );
    assert_eq!(
        purge.record_look(id, first.token, NOW).await,
        Err(DirectoryPurgeError::Lost)
    );
    purge.remove_repository(id, second.token).await.unwrap();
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
    insert into collection_marks (repository, address, marked_at) values ($r, $h, 0);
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
    insert into check_positions (repository) values ($r);
    insert into cache_refs
        (repository, folder, check_name, scope, scope_digest, cache_path, tree, changeset, declared)
        values ($r, '', 'build', array[''::bytea], $h, 'c', $h, $h, $h);
    insert into workspace_cache_refs (repository, instance, cache_path, tree)
        values ($r, 1, 'c', $h);
    insert into public_repositories (repository) values ($r);
    insert into job_secrets (repository, name, sealed, size) values ($r, 'TOKEN', decode('00', 'hex'), 8);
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
    insert into npm_packages (name, repository) values ('@acme/kit-' || $r, $r);
    insert into npm_versions (repository, package, version, manifest, digest, published_at)
        values ($r, '@acme/kit-' || $r, '1.0.0', '{}', decode(repeat('cd', 64), 'hex'), 0);
    insert into npm_dist_tags (repository, package, tag, version)
        values ($r, '@acme/kit-' || $r, 'latest', '1.0.0');
    insert into upload_grants (repository, id, principal, draft, address, size, expires_at)
        select $r, decode(repeat('01', 16), 'hex'), principal, 'd', $h, 1, 0 from members;
    insert into content_holds (repository, job, address, accepted_at) values ($r, 7, $h, 0);
    insert into chunked_files (repository, id, job, list, chunks, size, registered_at)
        values ($r, decode(repeat('02', 16), 'hex'), 7, $h, '', 0, 0);
    insert into ledger.changes (repository, change, term, at, who_principal, owner, record_digest)
        values ($r, $r, 1, now(), '00000000-0000-7000-8000-000000000009', '00000000-0000-7000-8000-000000000009', decode(md5('change' || $r) || md5('change'), 'hex'));
    insert into ledger.versions (repository, change, version, term, at, who_principal, generation,
            name, digest, made_how, record_digest)
        values ($r, $r, 1, 1, now(), '00000000-0000-7000-8000-000000000009', 1, 'n', 'd', 'sealed', decode(md5('version' || $r) || md5('version'), 'hex'));
    insert into ledger.edits values ($r, 'e', $r, 1, 1);
    insert into ledger.statements (repository, id, change, term, at, who_principal, generation,
            about_change, kind, record_digest)
        values ($r, '00000000-0000-7000-8000-000000000009', $r, 1, now(), '00000000-0000-7000-8000-000000000009', 2, $r, 'request', decode(md5('statement' || $r) || md5('statement'), 'hex'));
    insert into ledger.sessions (repository, id, term, at, who_principal, record_digest)
        values ($r, '00000000-0000-7000-8000-000000000009', 1, now(), '00000000-0000-7000-8000-000000000009', decode(md5('session' || $r) || md5('session'), 'hex'));
    insert into ledger.refs (repository, ref, position, last_move) values ($r, 'main', 1, $h);
    insert into ledger.moves (repository, ref, position, term, at, who_principal, record_digest)
        values ($r, 'main', 1, 1, now(), '00000000-0000-7000-8000-000000000009', decode(md5('move' || $r) || md5('move'), 'hex'));
    insert into ledger.move_filled values ($r, 'main', 1, 0, 'owner', '{}');
    insert into ledger.bodies (repository, digest) values ($r, 'b');
    insert into ledger.removals (repository, of, term, at, who_principal, reason, record_digest)
        values ($r, 'b', 1, now(), '00000000-0000-7000-8000-000000000009', 'personal', decode(md5('removal' || $r) || md5('removal'), 'hex'));
    insert into ledger.attempts (principal, id, repository)
        values ('00000000-0000-7000-8000-000000000009', md5($r::text)::uuid, $r);
";

/// The tables that name a repository, each with how many rows it holds for `repository`. A table
/// names one in the column `repository`, or several in `repositories`; what hangs on another of
/// these is counted with it. The history of permissions in `organisation` outlives a repository
/// (ADR 0117), so it is not among them.
#[cfg(test)]
async fn rows_of(connection: &mut PgConnection, repository: RepositoryId) -> Vec<(String, i64)> {
    let tables: Vec<(String, String)> = sqlx::query_as(
        "select case table_schema when 'public' then table_name::text \
                 else table_schema || '.' || table_name end, column_name::text \
         from information_schema.columns \
         where table_schema in ('public', 'ledger') \
             and column_name in ('repository', 'repositories') \
         order by 1",
    )
    .fetch_all(&mut *connection)
    .await
    .unwrap();
    let mut rows = Vec::new();
    for (table, column) in tables {
        let names = match column.as_str() {
            "repositories" => format!("{repository} = any(repositories)"),
            _ => format!("repository = {repository}"),
        };
        let count = AssertSqlSafe(format!("select count(*) from {table} where {names}"));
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
    directory
        .create_organisation(&organisation, &someone())
        .await
        .unwrap();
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
        looked: 0,
    };
    let (before, others) = (
        rows_of(&mut connection, purged).await,
        rows_of(&mut connection, kept).await,
    );
    // A table added without a row in ROWS is not shown to be purged.
    let unseeded: Vec<_> = before.iter().filter(|(_, held)| *held == 0).collect();
    assert_eq!(unseeded, Vec::<&(String, i64)>::new());

    let claimed = purge.claim(due, NOW, LEASE).await.unwrap().unwrap();
    assert!(
        matches!(claimed.condemned, Condemned::Repository { repository, .. } if repository == purged)
    );
    while purge.remove_rows(purged, claimed.token).await.unwrap() > 0 {}
    let after = rows_of(&mut connection, purged).await;
    purge
        .remove_repository(purged, claimed.token)
        .await
        .unwrap();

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
             update repositories set deleted_at = 0, deleted_with_organisation = true;
             insert into runner_registrations (organisation, principal, labels)
                select 'acme', principal, '{}' from members;
             insert into runner_pools (organisation, name, repositories, kinds, isolation)
                values ('acme', 'spare', '{}', 'runs', 'vm')",
        )
        .await
        .unwrap();
    let due = DueBefore {
        deletion: 0,
        import_progress: 0,
        looked: 0,
    };

    for id in ids {
        let claimed = purge.claim(due, NOW, LEASE).await.unwrap().unwrap();
        assert!(
            matches!(claimed.condemned, Condemned::Repository { repository, .. } if repository == id)
        );
        let removed = purge.remove_organisation(&organisation, claimed.token);
        assert_eq!(removed.await, Err(DirectoryPurgeError::Lost));
        while purge.remove_rows(id, claimed.token).await.unwrap() > 0 {}
        purge.remove_repository(id, claimed.token).await.unwrap();
    }
    let last = purge.claim(due, NOW, LEASE).await.unwrap().unwrap();
    assert_eq!(
        last.condemned,
        Condemned::Organisation(organisation.clone())
    );
    purge
        .remove_organisation(&organisation, last.token)
        .await
        .unwrap();

    let held: Vec<i64> = sqlx::query_scalar(
        "select count(*) from organisations union all select count(*) from members \
         union all select count(*) from teams union all select count(*) from team_members \
         union all select count(*) from runner_registrations \
         union all select count(*) from runner_pools",
    )
    .fetch_all(&mut connection)
    .await
    .unwrap();
    assert_eq!(held, [0; 6]);
    // A principal is a person, who may belong elsewhere.
    let principals: i64 = sqlx::query_scalar("select count(*) from principal_identities")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(principals, 1);
}

/// The pools left once `api` is purged, each with how many are registered in it, where `rules` were
/// set on `api`'s own pool before. `$other` stands for the id of `web`.
#[cfg(test)]
async fn pools_left(rules: &str) -> Vec<(String, i64)> {
    let harness = Harness::new().await;
    let (mut connection, [purged, kept]) = two_full_repositories(&harness).await;
    let change = format!(
        "update runner_pools set {} where name = 'repository-{purged}'",
        rules.replace("$other", &kept.to_string())
    );
    connection.execute(AssertSqlSafe(change)).await.unwrap();
    // The change closed the registration: it no longer names the repository.
    let closed = "select repository from runner_registrations order by id limit 1";
    let closed: i64 = sqlx::query_scalar(closed)
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(closed, 0);
    let purge = purge(&harness).await;
    let due = DueBefore {
        deletion: 0,
        import_progress: 0,
        looked: 0,
    };
    let claimed = purge.claim(due, NOW, LEASE).await.unwrap().unwrap();
    while purge.remove_rows(purged, claimed.token).await.unwrap() > 0 {}
    purge
        .remove_repository(purged, claimed.token)
        .await
        .unwrap();
    let left: Vec<(String, i64)> = sqlx::query_as(
        "select replace(replace(p.name, $1, 'api'), $2, 'web'), count(r.id) \
         from runner_pools p left join runner_registrations r on r.pool = p.id \
         group by p.id order by p.id",
    )
    .bind(purged.to_string())
    .bind(kept.to_string())
    .fetch_all(&mut connection)
    .await
    .unwrap();
    left
}

#[tokio::test]
async fn a_repositorys_own_pool_goes_with_it_though_its_registrations_name_no_repository() {
    let left = pools_left("isolation = 'vm'").await;

    assert_eq!(left, [("repository-web".to_owned(), 1)]);
}

#[tokio::test]
async fn a_pool_that_admits_another_repository_outlives_the_one_it_was_made_for() {
    let left = pools_left("repositories = repositories || $other::bigint").await;

    let kept = ["repository-api", "repository-web"].map(|name| (name.to_owned(), 1));
    assert_eq!(left, kept);
}

/// Every use of `claim` in turn, each of which must be refused as lost.
#[cfg(test)]
async fn assert_lost(purge: &PostgresDirectoryPurge, claim: &Claim) {
    let lost = Err(DirectoryPurgeError::Lost);
    assert_eq!(purge.renew(claim, LEASE).await, lost);
    match &claim.condemned {
        Condemned::Repository { repository, .. } => {
            let rows = purge.remove_rows(*repository, claim.token).await;
            assert_eq!(rows, Err(DirectoryPurgeError::Lost));
            let removed = purge.remove_repository(*repository, claim.token).await;
            assert_eq!(removed, lost);
        }
        Condemned::Organisation(organisation) => {
            let removed = purge.remove_organisation(organisation, claim.token).await;
            assert_eq!(removed, lost);
        }
    }
}

#[tokio::test]
async fn a_lapsed_claim_taken_again_is_the_later_holders_alone() {
    let harness = Harness::new().await;
    let (mut connection, [purged, _]) = two_full_repositories(&harness).await;
    let purge = purge(&harness).await;
    let due = DueBefore {
        deletion: 0,
        import_progress: 0,
        looked: 0,
    };
    let rows = rows_of(&mut connection, purged).await;
    let earlier = purge.claim(due, NOW, LEASE).await.unwrap().unwrap();
    // The control: until it is taken again the claim is its holder's. The renewal holds it for a
    // lease from the database's clock, which a claim from far later still takes again.
    purge.renew(&earlier, LEASE).await.unwrap();
    let later = purge.claim(due, LATER, LEASE).await.unwrap().unwrap();
    assert_eq!(later.condemned, earlier.condemned);

    assert_lost(&purge, &earlier).await;

    assert_eq!(rows_of(&mut connection, purged).await, rows);
    let until: i64 = sqlx::query_scalar(
        "select purge_lease_expires_at from repositories where deleted_at is not null",
    )
    .fetch_one(&mut connection)
    .await
    .unwrap();
    assert_eq!(until, LATER + LEASE);
    while purge.remove_rows(purged, later.token).await.unwrap() > 0 {}
    purge.remove_repository(purged, later.token).await.unwrap();
    assert_lost(&purge, &later).await;
}

#[tokio::test]
async fn a_renewal_writes_the_expiry_by_the_databases_clock_and_not_the_workers() {
    let harness = Harness::new().await;
    let (mut connection, _) = two_full_repositories(&harness).await;
    let purge = purge(&harness).await;
    let due = DueBefore {
        deletion: 0,
        import_progress: 0,
        looked: 0,
    };
    // A worker whose clock reads `NOW`, long before the database's.
    let claim = purge.claim(due, NOW, LEASE).await.unwrap().unwrap();
    let database_now = "select floor(extract(epoch from now()))::bigint";
    let before: i64 = sqlx::query_scalar(database_now)
        .fetch_one(&mut connection)
        .await
        .unwrap();

    purge.renew(&claim, LEASE).await.unwrap();

    let after: i64 = sqlx::query_scalar(database_now)
        .fetch_one(&mut connection)
        .await
        .unwrap();
    let until: i64 = sqlx::query_scalar(
        "select purge_lease_expires_at from repositories where purge_claim is not null",
    )
    .fetch_one(&mut connection)
    .await
    .unwrap();
    assert!(
        (before + LEASE..=after + LEASE).contains(&until),
        "{before} {until} {after}"
    );
    // Another worker whose clock reads a lease past the worker's own finds the claim still held.
    assert_eq!(
        purge.claim(due, NOW + 2 * LEASE, LEASE).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn an_earlier_claim_on_an_organisation_does_not_reach_a_later_one_of_its_name() {
    let harness = Harness::new().await;
    let purge = purge(&harness).await;
    let organisation: OrganisationName = "acme".parse().unwrap();
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    let due = DueBefore {
        deletion: 0,
        import_progress: 0,
        looked: 0,
    };
    let delete = "update organisations set deleted_at = 0";
    let directory = &harness.directory;
    directory
        .create_organisation(&organisation, &someone())
        .await
        .unwrap();
    connection.execute(delete).await.unwrap();
    let earlier = purge.claim(due, NOW, LEASE).await.unwrap().unwrap();
    let later = purge.claim(due, NOW + LEASE, LEASE).await.unwrap().unwrap();
    assert_lost(&purge, &earlier).await;
    purge
        .remove_organisation(&organisation, later.token)
        .await
        .unwrap();

    directory
        .create_organisation(&organisation, &someone())
        .await
        .unwrap();
    assert_lost(&purge, &later).await;
    connection.execute(delete).await.unwrap();
    let again = purge.claim(due, NOW, LEASE).await.unwrap().unwrap();

    assert_lost(&purge, &later).await;
    purge
        .remove_organisation(&organisation, again.token)
        .await
        .unwrap();
}

/// The previous version's statements that bring something back, each as it sends it: they know no
/// claim. `$1` and `$2` are the names of an organisation and a repository.
const UNDELETE_REPOSITORY: &str = "with back as ( \
         update repositories set deleted_at = null, deleted_by = null, \
             deleted_with_organisation = false, \
             change_sequence = change_sequence + 1 \
         where organisation = $1 and name = $2 and deleted_at is not null \
         returning id, organisation, name, change_sequence) \
     insert into directory_outbox (repository, organisation, name, kind, sequence) \
     select id, organisation, name, 'created', change_sequence from back \
     returning repository";
const UNDELETE_ORGANISATION: &str = "update organisations set deleted_at = null, deleted_by = null \
     where name = $1 and deleted_at is not null";
const UNDELETE_ITS_REPOSITORIES: &str = "with back as ( \
         update repositories set deleted_at = null, deleted_by = null, \
             deleted_with_organisation = false, \
             change_sequence = change_sequence + 1 \
         where organisation = $1 and deleted_with_organisation \
         returning id, organisation, name, change_sequence) \
     insert into directory_outbox (repository, organisation, name, kind, sequence) \
     select id, organisation, name, 'created', change_sequence from back order by id \
     returning repository";
const REVEAL: &str = "update repositories set hidden = false where id = $1 and hidden \
     returning organisation, name, change_sequence";

/// How many rows `sent` changed, or the constraint that refused it.
#[cfg(test)]
fn refusal(sent: Result<sqlx::postgres::PgQueryResult, sqlx::Error>) -> Result<u64, String> {
    match sent {
        Ok(done) => Ok(done.rows_affected()),
        Err(sqlx::Error::Database(error)) => Err(error.constraint().unwrap().to_owned()),
        Err(error) => panic!("{error}"),
    }
}

#[tokio::test]
async fn the_previous_versions_undeletion_of_a_repository_is_refused_once_it_is_claimed() {
    let harness = Harness::new().await;
    let (mut connection, [id, _]) = two_full_repositories(&harness).await;
    let purge = purge(&harness).await;
    let due = DueBefore {
        deletion: 0,
        import_progress: 0,
        looked: 0,
    };
    // The control: without a claim the same statement restores it.
    let undelete = || sqlx::query(UNDELETE_REPOSITORY).bind("acme").bind("api");
    assert_eq!(refusal(undelete().execute(&mut connection).await), Ok(1));
    connection
        .execute("update repositories set deleted_at = 0 where name = 'api'")
        .await
        .unwrap();
    let claimed = purge.claim(due, NOW, LEASE).await.unwrap().unwrap();

    let refused = refusal(undelete().execute(&mut connection).await);

    assert_eq!(refused, Err("repositories_purged_is_gone".to_owned()));
    // Nor does a lapsed lease let it back: part of it may be removed.
    assert!(purge.remove_rows(id, claimed.token).await.unwrap() > 0);
}

#[tokio::test]
async fn the_previous_versions_undeletion_of_an_organisation_is_refused_once_a_claim_covers_it() {
    let harness = Harness::new().await;
    let (mut connection, ids) = two_full_repositories(&harness).await;
    let purge = purge(&harness).await;
    let due = DueBefore {
        deletion: 0,
        import_progress: 0,
        looked: 0,
    };
    let delete = "update organisations set deleted_at = 0; \
         update repositories set deleted_at = 0, deleted_with_organisation = true";
    connection.execute(delete).await.unwrap();
    // The control: without a claim the same statements restore both.
    let undelete = || sqlx::query(UNDELETE_ORGANISATION).bind("acme");
    let restore = || sqlx::query(UNDELETE_ITS_REPOSITORIES).bind("acme");
    assert_eq!(refusal(undelete().execute(&mut connection).await), Ok(1));
    assert_eq!(refusal(restore().execute(&mut connection).await), Ok(2));
    connection.execute(delete).await.unwrap();

    let held = Err("organisations_purged_is_gone".to_owned());
    for id in ids {
        let claimed = purge.claim(due, NOW, LEASE).await.unwrap().unwrap();
        assert_eq!(refusal(undelete().execute(&mut connection).await), held);
        let restored = refusal(restore().execute(&mut connection).await);
        assert_eq!(restored, Err("repositories_purged_is_gone".to_owned()));
        while purge.remove_rows(id, claimed.token).await.unwrap() > 0 {}
        purge.remove_repository(id, claimed.token).await.unwrap();
    }
    purge.claim(due, NOW, LEASE).await.unwrap().unwrap();
    assert_eq!(refusal(undelete().execute(&mut connection).await), held);
}

#[tokio::test]
async fn the_previous_version_reveals_an_import_unless_it_is_claimed() {
    let harness = Harness::new().await;
    let (organisation, name, id) = hidden_import(&harness).await;
    let purge = purge(&harness).await;
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    let abandoned = DueBefore {
        deletion: 0,
        import_progress: LATER,
        looked: 0,
    };
    let reveal = |id: RepositoryId| sqlx::query(REVEAL).bind(i64::try_from(id.value()).unwrap());
    assert_eq!(refusal(reveal(id).execute(&mut connection).await), Ok(1));
    let undelete = sqlx::query(UNDELETE_REPOSITORY)
        .bind(organisation.as_str())
        .bind(name.as_str());
    connection
        .execute("update repositories set deleted_at = 0")
        .await
        .unwrap();
    assert_eq!(refusal(undelete.execute(&mut connection).await), Ok(1));
    let other = "other".parse().unwrap();
    let directory = &harness.directory;
    let hidden = directory.create_hidden_repository(&organisation, &other);
    let hidden = hidden.await.unwrap();
    purge.claim(abandoned, NOW, LEASE).await.unwrap().unwrap();

    let refused = refusal(reveal(hidden).execute(&mut connection).await);

    assert_eq!(refused, Err("repositories_purged_is_gone".to_owned()));
}
