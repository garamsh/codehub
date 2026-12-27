//! The store's commits against PostgreSQL: the shared contract, and what only a connection shows,
//! the round trips of a landing, a server killed at each step of it, and a sweep between two.

#[cfg(test)]
pub mod common;

use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use adapter_postgres::{
    Database, PostgresChangesetLog, PostgresCommits, PostgresDerivedData, PostgresLedger,
};
use app::domain::organisation::principal::Caller;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::ancestry::Skip;
use app::domain::store::tree::Tree;
use app::port::driven::ledger::changeset_log::ChangesetLog;
use app::port::driven::store::collection_marks::CollectionMarks;
use app::port::driven::store::commits::{Commits, CommitsError, NewCommit};
use app::port::driven::store::object_store::ObjectStore;
use app::port::driving::workspaces::source_control::{
    LandError, Landed, Landing, SourceControl, SourceControlError,
};
use app::use_case::environment::BackgroundEnvironment;
use app::use_case::organisation::bundle_writing::Unstopped;
use app::use_case::store::collection::{Collect, CollectionPorts, GRACE};
use app::use_case::workspaces::source_control::{SourceControlAdapters, SourceControlService};
use common::Harness;
use common::proxy::{Fault, Proxy};
use ledger::domain::chain::breaks;
use ledger::domain::field::{Count, Id, Text};
use ledger::domain::landing::MAIN;
use ledger::domain::record::{MoveRecord, Recorded};
use ledger::port::driven::ledger::LedgerError;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use test_support::contract::{Deployment, MAX_UPLOAD_SIZE, RealTime, commits, draft};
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

/// Source control as one server runs it: the adapters a landing writes through over one connection
/// that goes through a proxy to the harness's database, and the harness's others.
#[cfg(test)]
struct Server {
    proxy: Proxy,
    source_control: SourceControlService,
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
        let adapters = SourceControlAdapters {
            objects: harness.objects.clone(),
            incoming: harness.objects.clone(),
            holds: harness.holds.clone(),
            log: Arc::new(PostgresChangesetLog::new(&database)),
            derived: Arc::new(PostgresDerivedData::new(&database)),
            commits: Arc::new(PostgresCommits::new(&database)),
            landings: Arc::new(PostgresLedger::new(&database)),
            drafts: harness.drafts.clone(),
            cache_refs: harness.cache_refs.clone(),
            queue: harness.queue.clone(),
            releases: harness.releases.clone(),
            directory: harness.directory.clone(),
            authorisation: harness.authorisation().clone(),
            definitions: harness.definitions.clone(),
        };
        Self {
            proxy,
            source_control: SourceControlService::new(adapters, MAX_UPLOAD_SIZE),
        }
    }

    /// Lands `ada`'s draft `name` as the attempt `attempt`.
    async fn land(
        &self,
        ada: &Caller,
        repository: RepositoryId,
        name: &str,
        attempt: Option<Id>,
    ) -> Result<Landed, LandError> {
        let landing = Landing {
            message: name.to_owned(),
            timestamp: 0,
        };
        let landed = self
            .source_control
            .land(ada, repository, &draft(name), landing, attempt)
            .await;
        landed.map_err(|error| {
            if let SourceControlError::Land(error) = error {
                error
            } else {
                panic!("{error}")
            }
        })
    }

    /// The round trips its one busiest connection has made, which leaves out the supervisor's
    /// probe, on a connection of its own.
    fn round_trips(&self) -> u64 {
        self.proxy.round_trips().into_iter().max().unwrap_or(0)
    }
}

/// An attempt id.
#[cfg(test)]
fn attempt() -> Id {
    "01890a5d-ac96-774b-bcce-b302099a8057".parse().unwrap()
}

/// The moves of `main` recorded, in order, whose digests hold.
#[cfg(test)]
async fn moves(harness: &Harness, repository: RepositoryId) -> Vec<Recorded<MoveRecord>> {
    let of = Count::new(repository.value()).unwrap();
    let moves = harness
        .ledger()
        .moves(of, &Text::from(MAIN), Count::ZERO)
        .await
        .unwrap();
    assert_eq!(breaks(&moves), Vec::new());
    moves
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
    let repo = harness.repository(&ada, "acme").await;
    let server = Server::over(&harness).await;
    for (name, path) in [("one", "a/b/one"), ("two", "a/c/two")] {
        repo.stage(&ada, &draft(name), &[(path, "1\n")]).await;
        if name == "one" {
            server.land(&ada, repo.id, name, None).await.unwrap();
        }
    }
    // Opened before `two` lands, so what `main` changed since is looked for.
    for (name, path) in [("three", "a/b/three"), ("four", "a/c/four")] {
        repo.stage(&ada, &draft(name), &[(path, "3\n")]).await;
    }
    let ahead = server.land(&ada, repo.id, "two", None).await.unwrap();

    let before = server.round_trips();
    let landed = server.land(&ada, repo.id, "three", None).await.unwrap();
    let after = server.round_trips();

    assert_eq!(after - before, 3);
    let landed = harness.log.get(repo.id, landed.changeset).await.unwrap();
    assert_eq!(landed.parents, [ahead.changeset]);

    // Control: a server that holds no folder reads them, and lands the same way.
    let cold = Server::over(&harness).await;
    let before = cold.round_trips();
    cold.land(&ada, repo.id, "four", None).await.unwrap();
    assert!(cold.round_trips() - before > 6);
}

/// What `ledger.land` says of a landing it made: the word as a value, with its length before it,
/// which no name of a column has.
#[cfg(test)]
const LANDED: &[u8] = b"\0\0\0\x06landed";

/// The row the write of a commit answers: of two columns, no file refused and when the hold ends.
#[cfg(test)]
const WRITTEN: &[u8] = b"\0\x02\xff\xff\xff\xff\0\0\0\x08";

#[tokio::test]
async fn a_landing_cut_off_while_it_writes_its_commit_writes_it_once_and_lands() {
    // The connection fails before the server gets the statement, and after it has committed.
    for fault in [
        Fault::Request(b"insert into changeset_skips"),
        Fault::Reply(WRITTEN),
    ] {
        let harness = Harness::new().await;
        let ada = harness.caller("ada").await;
        let repo = harness.repository(&ada, "acme").await;
        repo.stage(&ada, &draft("a"), &[("a", "1\n")]).await;
        let server = Server::over(&harness).await;

        server.proxy.arm(fault);
        let landed = server.land(&ada, repo.id, "a", None).await;

        assert!(server.proxy.spent(), "the connection was failed");
        assert_eq!(rows(&harness).await, [1, 1, 1]);
        assert_eq!(repo.main().await, Some(landed.unwrap().changeset));
    }
}

/// A server that wrote the commit of the draft `a`, and stopped before `main` moved to it.
#[cfg(test)]
async fn stopped_before_the_move(harness: &Harness, ada: &Caller, repository: RepositoryId) {
    let server = Server::over(harness).await;
    server.proxy.kill_at(Fault::Request(b"ledger.land"));
    let cut_off = server.land(ada, repository, "a", Some(attempt())).await;
    assert!(server.proxy.spent(), "the connection was failed");
    assert!(
        matches!(
            cut_off,
            Err(LandError::Unknown { .. } | LandError::Ledger(LedgerError::Backend(_)))
        ),
        "{cut_off:?}"
    );
}

/// A server killed at any step of a landing leaves the whole of it or none, and the same landing
/// asked again with its id, of another server, lands once and says what it did.
#[tokio::test]
async fn a_server_killed_at_any_step_leaves_a_landing_whole_or_not_at_all() {
    // Whether the landing is there once the server is gone, none where either is right: the
    // statement reached the database as the connection broke.
    let steps = [
        (Fault::Request(b"clock_timestamp()"), Some(false)),
        (Fault::Request(b"insert into changeset_skips"), Some(false)),
        (Fault::Reply(WRITTEN), Some(false)),
        (Fault::Request(b"ledger.land"), Some(false)),
        (Fault::HeldRequest(b"ledger.land"), None),
        (Fault::Reply(LANDED), Some(true)),
    ];
    for (step, (fault, there)) in steps.into_iter().enumerate() {
        let harness = Harness::new().await;
        let ada = harness.caller("ada").await;
        let repo = harness.repository(&ada, "acme").await;
        repo.stage(&ada, &draft("a"), &[("a", "1\n")]).await;
        let server = Server::over(&harness).await;
        server.proxy.release();
        server.proxy.kill_at(fault);
        let cut_off = server.land(&ada, repo.id, "a", Some(attempt())).await;
        assert!(server.proxy.spent(), "step {step}: the server was killed");
        assert!(cut_off.is_err(), "step {step}: {cut_off:?}");

        let main = repo.main().await;
        let recorded = moves(&harness, repo.id).await;
        assert_eq!(main.is_some(), !recorded.is_empty(), "step {step}");
        if let Some(there) = there {
            assert_eq!(main.is_some(), there, "step {step}");
        }

        let landed = Server::over(&harness)
            .await
            .land(&ada, repo.id, "a", Some(attempt()))
            .await
            .unwrap();
        assert_eq!(landed.position, 1, "step {step}");
        assert_eq!(landed.attempt, attempt());
        if main.is_some() {
            assert_eq!(main, Some(landed.changeset), "step {step}");
        }
        assert_eq!(repo.main().await, Some(landed.changeset), "step {step}");
        assert_eq!(moves(&harness, repo.id).await.len(), 1, "step {step}");
        assert_eq!(rows(&harness).await, [1, 1, 1], "step {step}: one commit");
    }
}

#[tokio::test]
async fn a_sweep_between_the_store_and_the_move_removes_nothing_the_landing_names() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let repository = repo.id;
    repo.stage(&ada, &draft("a"), &[("a", "1\n")]).await;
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
    stopped_before_the_move(&harness, &ada, repository).await;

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
    let server = Server::over(&harness).await;
    let landed = server.land(&ada, repository, "a", None).await;
    assert_eq!(repo.main().await, Some(landed.unwrap().changeset));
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
