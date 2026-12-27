//! The store's commits against PostgreSQL: the shared contract, and what only a connection shows,
//! the round trips of a landing, a server that stops at each step of it, and a sweep between two.

#[cfg(test)]
pub mod common;

use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use adapter_postgres::{Database, PostgresChangesetLog, PostgresCommits, PostgresDerivedData};
use app::domain::ledger::changeset::Change;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::ancestry::Skip;
use app::domain::store::file::{File, FileKind};
use app::domain::store::tree::Tree;
use app::domain::workspaces::draft::{Draft, Instance};
use app::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use app::port::driven::store::collection_marks::CollectionMarks;
use app::port::driven::store::commits::{Commits, CommitsError, NewCommit};
use app::port::driven::store::object_store::ObjectStore;
use app::port::driving::workspaces::source_control::{LandError, Landing};
use app::use_case::environment::BackgroundEnvironment;
use app::use_case::ledger::land::land;
use app::use_case::ledger::landing_attempts::LandingAttempts;
use app::use_case::organisation::bundle_writing::Unstopped;
use app::use_case::store::collection::{Collect, CollectionPorts, GRACE};
use common::Harness;
use common::proxy::{Fault, Proxy};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use test_support::contract::{Deployment, RealTime, commits};
use tokio::time::timeout;

#[tokio::test]
async fn a_commit_is_written_with_all_it_carries_and_held_an_hour() {
    commits::a_commit_is_written_with_all_it_carries_and_held_an_hour::<Harness>().await;
}

#[tokio::test]
async fn a_commit_removes_the_marks_of_what_it_adds_or_is_refused() {
    commits::a_commit_removes_the_marks_of_what_it_adds_or_is_refused::<Harness>().await;
}

#[tokio::test]
async fn a_landing_names_only_files_no_sweep_has_claimed() {
    commits::a_landing_names_only_files_no_sweep_has_claimed::<Harness>().await;
}

/// How long a step that waits for another may take.
#[cfg(test)]
const BOUND: Duration = Duration::from_secs(30);

/// The adapters a landing writes through, over one connection that goes through a proxy to the
/// harness's database.
#[cfg(test)]
struct Server {
    proxy: Proxy,
    log: PostgresChangesetLog,
    derived: PostgresDerivedData,
    commits: PostgresCommits,
}

#[cfg(test)]
impl Server {
    async fn over(harness: &Harness) -> Self {
        let url = harness.url();
        let options = PgConnectOptions::from_str(&url).unwrap();
        let upstream = format!("{}:{}", options.get_host(), options.get_port());
        let proxy = Proxy::start(upstream.clone()).await;
        let database = Database::connect(&proxy.url(&url, &upstream), 1)
            .await
            .unwrap();
        Self {
            proxy,
            log: PostgresChangesetLog::new(&database),
            derived: PostgresDerivedData::new(&database),
            commits: PostgresCommits::new(&database),
        }
    }

    /// Lands a change writing `content` at `path`, made on `base`.
    async fn land(
        &self,
        harness: &Harness,
        repository: RepositoryId,
        base: Option<Address>,
        path: &str,
        content: &str,
    ) -> Result<Address, LandError> {
        let content = harness
            .objects
            .put(repository, content.as_bytes().to_vec())
            .await
            .unwrap();
        let file = File {
            chunked: false,
            kind: FileKind::Regular,
            content,
        };
        let staged = Draft {
            instance: Instance::new(0),
            version: 0,
            base,
            description: String::new(),
            recorded_at: 0,
            changes: BTreeMap::from([(path.parse().unwrap(), Change::File(file))]),
            actor: None,
        };
        let landing = Landing {
            message: path.to_owned(),
            timestamp: 0,
        };
        land(
            &*harness.objects,
            &self.log,
            &self.derived,
            &self.commits,
            repository,
            "ada",
            staged,
            landing,
            LandingAttempts::default(),
        )
        .await
    }
}

/// How many rows each table a landing's commit is written to holds.
#[cfg(test)]
async fn rows(harness: &Harness) -> Vec<i64> {
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    sqlx::query_scalar(
        "select count(*) from changesets union all select count(*) from tree_roots \
         union all select count(*) from changeset_skips",
    )
    .fetch_all(&mut connection)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_landing_whose_folders_are_in_memory_takes_three_round_trips() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    let repository = harness.repository(&ada, "acme").await.id;
    let server = Server::over(&harness).await;
    let base = server
        .land(&harness, repository, None, "a/b/one", "1\n")
        .await
        .unwrap();
    let ahead = server
        .land(&harness, repository, Some(base), "a/c/two", "2\n")
        .await
        .unwrap();
    // The statement of a swap is new each time, and is prepared in a round trip of its own.
    let statement_prepared = 1;

    let before = server.proxy.round_trips();
    let landed = server
        .land(&harness, repository, Some(base), "a/b/three", "3\n")
        .await
        .unwrap();
    let after = server.proxy.round_trips();

    // The supervisor's probe, on a connection of its own, makes at most one a second.
    let made = after
        .iter()
        .zip(before.iter().chain(std::iter::repeat(&0)))
        .map(|(after, before)| after - before)
        .max();
    assert_eq!(made, Some(3 + statement_prepared));
    let landed = harness.log.get(repository, landed).await.unwrap();
    assert_eq!(landed.parents, [ahead]);

    // Control: a server that holds no folder reads them, and lands the same way.
    let cold = Server::over(&harness).await;
    let before = cold.proxy.round_trips().iter().sum::<u64>();
    cold.land(&harness, repository, Some(base), "a/c/four", "4\n")
        .await
        .unwrap();
    assert!(cold.proxy.round_trips().iter().sum::<u64>() - before > 6);
}

#[tokio::test]
async fn a_landing_cut_off_while_it_writes_its_commit_writes_it_once_and_lands() {
    // The connection fails before the server gets the statement, and after it has committed.
    for fault in [
        Fault::Request(b"insert into changeset_skips"),
        Fault::Reply(b"SELECT 1\0"),
    ] {
        let harness = Harness::new().await;
        let ada = harness.caller("ada").await;
        let repository = harness.repository(&ada, "acme").await.id;
        let server = Server::over(&harness).await;

        server.proxy.arm(fault);
        let landed = server.land(&harness, repository, None, "a", "1\n").await;

        assert!(server.proxy.spent(), "the connection was failed");
        assert_eq!(rows(&harness).await, [1, 1, 1]);
        let main = harness.log.read_ref(repository, Ref::Main).await.unwrap();
        assert_eq!(main, Some(landed.unwrap()));
    }
}

/// A server that wrote the commit of a landing, and stopped before `main` moved to it.
#[cfg(test)]
async fn stopped_before_the_swap(harness: &Harness, repository: RepositoryId) -> Server {
    let server = Server::over(harness).await;
    server.proxy.arm(Fault::Request(b"insert into owed_checks"));
    let cut_off = server.land(harness, repository, None, "a", "1\n").await;
    assert!(server.proxy.spent(), "the connection was failed");
    assert!(
        matches!(cut_off, Err(LandError::Log(ChangesetLogError::Backend(_)))),
        "{cut_off:?}"
    );
    server
}

#[tokio::test]
async fn a_server_that_stops_between_the_store_and_the_swap_leaves_main_and_the_landing_succeeds() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    let repository = harness.repository(&ada, "acme").await.id;
    stopped_before_the_swap(&harness, repository).await;
    assert_eq!(
        harness.log.read_ref(repository, Ref::Main).await,
        Ok(None),
        "main is where it was"
    );
    assert_eq!(rows(&harness).await, [1, 1, 1]);

    let server = Server::over(&harness).await;
    let landed = server
        .land(&harness, repository, None, "a", "1\n")
        .await
        .unwrap();

    assert_eq!(
        harness.log.read_ref(repository, Ref::Main).await,
        Ok(Some(landed))
    );
    assert_eq!(rows(&harness).await, [1, 1, 1], "the same commit");
}

#[tokio::test]
async fn a_sweep_between_the_store_and_the_swap_removes_nothing_the_landing_names() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    let repository = harness.repository(&ada, "acme").await.id;
    let (named, unnamed) = (Address::of(b"1\n"), Address::of(b"unnamed"));
    let put = harness.objects.put(repository, b"unnamed".to_vec()).await;
    assert_eq!(put, Ok(unnamed));
    // An earlier sweep marked both, so the next one would claim them.
    let grace = i64::try_from(GRACE.as_secs()).unwrap();
    let now = RealTime.now() + grace + 60;
    harness
        .marks
        .mark(repository, &[named, unnamed], now - grace)
        .await
        .unwrap();
    let server = stopped_before_the_swap(&harness, repository).await;

    let ports = CollectionPorts {
        objects: harness.objects.clone(),
        marks: harness.marks.clone(),
        holds: harness.holds.clone(),
        log: harness.log.clone(),
        drafts: harness.drafts.clone(),
        cache_refs: harness.cache_refs.clone(),
        queue: harness.queue.clone(),
    };
    for at in [now, now + grace] {
        let sweep = Collect {
            ports: &ports,
            grace: GRACE,
            progress: &Unstopped,
        };
        sweep.run(repository, at).await.unwrap();
    }

    // Control: the sweeps deleted what nothing names.
    assert_eq!(harness.objects.exists(repository, unnamed).await, Ok(false));
    assert_eq!(harness.objects.exists(repository, named).await, Ok(true));
    let landed = server.land(&harness, repository, None, "a", "1\n").await;
    assert_eq!(
        harness.log.read_ref(repository, Ref::Main).await,
        Ok(Some(landed.unwrap()))
    );
}

#[tokio::test]
async fn a_write_waits_for_a_claim_of_what_it_adds_and_is_then_refused() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    let repository = harness.repository(&ada, "acme").await.id;
    let added = Address::of(b"added");
    harness.marks.mark(repository, &[added], 10).await.unwrap();
    let root = Tree::default();
    let commit = NewCommit {
        encoding: b"a commit".to_vec(),
        root: root.address().unwrap(),
        folders: BTreeMap::from([(root.address().unwrap(), root)]),
        skip: Skip::ROOT,
        adds: vec![added],
    };
    let mut sweep = PgConnection::connect(&harness.url()).await.unwrap();
    let mut claiming = sweep.begin().await.unwrap();
    sqlx::query("update collection_marks set claimed = true")
        .execute(&mut *claiming)
        .await
        .unwrap();

    let commits = Arc::clone(&harness.commits);
    let write = tokio::spawn(async move { commits.write(repository, &commit).await });
    let mut watcher = PgConnection::connect(&harness.url()).await.unwrap();
    timeout(BOUND, async {
        while !sqlx::query_scalar::<_, bool>(
            "select exists (select from pg_stat_activity \
             where datname = current_database() and wait_event_type = 'Lock')",
        )
        .fetch_one(&mut watcher)
        .await
        .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the write waits for the claim");
    claiming.commit().await.unwrap();

    let written = timeout(BOUND, write).await.unwrap().unwrap();
    assert_eq!(written, Err(CommitsError::Missing(added)));
    assert_eq!(rows(&harness).await, [0, 0, 0]);
}
