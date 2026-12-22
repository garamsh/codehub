//! Migration 0019 over a log that already holds changesets: each gets the skip list entry that
//! the domain's jump rule gives it.

use std::collections::BTreeMap;

use app::domain::source::address::Address;
use app::domain::source::ancestry::Skip;
use app::domain::source::changeset::Changeset;
use sqlx::{Connection, PgConnection};
use test_support::TestDatabase;

/// The migrations before 0019, in order.
#[cfg(test)]
const BEFORE: [&str; 17] = [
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
];

/// Migration 0019, the one under test.
#[cfg(test)]
const SKIPS: &str = include_str!("../migrations/0019_changeset_skips.sql");

/// A `changeset_skips` row: changeset, depth, parent, jump and the jump's depth.
#[cfg(test)]
type Row = (Vec<u8>, i64, Option<Vec<u8>>, Option<Vec<u8>>, Option<i64>);

/// Appends a changeset with `parents` to `log`, a list in log order, and returns its address.
#[cfg(test)]
fn changeset(log: &mut Vec<(Address, Changeset)>, parents: Vec<Address>) -> Address {
    let changeset = Changeset {
        parents,
        author: "ada".to_owned(),
        timestamp: 0,
        message: log.len().to_string(),
        changes: BTreeMap::new(),
    };
    let id = changeset.id().unwrap();
    log.push((id, changeset));
    id
}

#[tokio::test]
async fn the_backfill_matches_recomputation() {
    // A chain of 40, a branch off its tenth changeset, and a merge of the two.
    let mut log = Vec::new();
    let mut chain = vec![changeset(&mut log, Vec::new())];
    for n in 1..40 {
        let id = changeset(&mut log, vec![chain[n - 1]]);
        chain.push(id);
    }
    let mut side = chain[9];
    for _ in 0..5 {
        side = changeset(&mut log, vec![side]);
    }
    changeset(&mut log, vec![chain[39], side]);

    let database = TestDatabase::new().await;
    let mut connection = PgConnection::connect(&database.url()).await.unwrap();
    for migration in BEFORE {
        sqlx::raw_sql(migration)
            .execute(&mut connection)
            .await
            .unwrap();
    }
    sqlx::raw_sql(
        "insert into organisations (name) values ('acme'); \
         insert into repositories (organisation, name) values ('acme', 'app');",
    )
    .execute(&mut connection)
    .await
    .unwrap();
    for (id, changeset) in &log {
        sqlx::query(
            "insert into changesets (repository, id, encoding) \
             select id, $1, $2 from repositories",
        )
        .bind(id.digest().as_slice())
        .bind(changeset.encode().unwrap())
        .execute(&mut connection)
        .await
        .unwrap();
    }

    sqlx::raw_sql(SKIPS).execute(&mut connection).await.unwrap();

    let mut expected: BTreeMap<Address, Skip> = BTreeMap::new();
    for (id, changeset) in &log {
        let skip = match changeset.parents.first() {
            None => Skip::ROOT,
            Some(parent_id) => {
                let parent = expected[parent_id];
                let jumped = parent.jump.map(|jump| expected[&jump.changeset]);
                Skip::child(*parent_id, &parent, jumped.as_ref())
            }
        };
        expected.insert(*id, skip);
    }
    let digest = |address: Address| address.digest().to_vec();
    let mut expected: Vec<Row> = expected
        .into_iter()
        .map(|(id, skip)| {
            (
                digest(id),
                i64::try_from(skip.depth).unwrap(),
                skip.parent.map(digest),
                skip.jump.map(|jump| digest(jump.changeset)),
                skip.jump.map(|jump| i64::try_from(jump.depth).unwrap()),
            )
        })
        .collect();
    expected.sort();
    let rows: Vec<Row> = sqlx::query_as(
        "select changeset, depth, parent, jump, jump_depth from changeset_skips order by changeset",
    )
    .fetch_all(&mut connection)
    .await
    .unwrap();
    assert_eq!(rows, expected);
}
