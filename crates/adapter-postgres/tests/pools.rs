//! The migration that turns existing registrations into pools, what the previous release may claim
//! after it, and a pool changed while a claim is under way.

#[cfg(test)]
pub mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use app::domain::checks::check::{Command, Timeout};
use app::domain::checks::job_token::JobTokenHash;
use app::domain::checks::pool::{Isolation, PoolKinds, PoolName, RunnerStatement};
use app::domain::checks::run::NewRun;
use app::domain::checks::runner::RegistrationId;
use app::domain::organisation::principal::Caller;
use app::domain::store::path::Prefix;
use app::domain::workspaces::draft::Instance;
use app::port::driven::checks::job_queue::JobQueue;
use app::port::driving::checks::runners::{PoolRequest, Runners, Scope};
use app::port::driving::organisation::repositories::Repositories;
use common::Harness;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use test_support::TestDatabase;
use test_support::contract::Deployment;
use test_support::contract::runner_deployment::{
    RunnerDeployment, check, labels, land_checks, organisation,
};

/// The migration under test.
#[cfg(test)]
const POOLS: &str = include_str!("../migrations/0035_runner_pools.sql");

/// What the migration reads of the schema before it.
#[cfg(test)]
const BEFORE: &str = "create table organisations (name text primary key); \
    create table repositories (id bigint primary key, organisation text not null, \
        unique (id, organisation)); \
    create table runner_registrations (id bigint generated always as identity primary key, \
        organisation text not null, repository bigint, issuer text not null, \
        subject text not null, labels text[] not null, \
        constraint runner_registrations_repository_organisation \
        foreign key (repository, organisation) references repositories (id, organisation)); \
    create table jobs (id bigint primary key); \
    create table runs (id bigint primary key); \
    insert into organisations values ('acme'); \
    insert into repositories values (7, 'acme'); \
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

/// The claim of a job as the release before pools sends it, answering the job it took.
#[cfg(test)]
const PREVIOUS_JOB_CLAIM: &str = "with next as ( \
     select j.id as job, r.id as registration \
     from jobs j \
     join runner_registrations r \
         on r.id = any($1) \
         and r.organisation = j.organisation \
         and (r.repository is null or r.repository = j.repository) \
         and j.check_labels <@ r.labels \
     where j.state = 'queued' \
         and not exists (select 1 from repositories d \
             where d.id = j.repository and d.deleted_at is not null) \
     order by j.id, r.id \
     limit 1 \
     for update of j skip locked) \
 update jobs set state = 'running', runner = next.registration, \
     lease_expires_at = $2 + $3, deadline = $2 + jobs.timeout_seconds, \
     updated_at = now(), token_hash = $4, reported_by_job = false \
 from next where jobs.id = next.job \
 returning id";

/// The claim of a run as the release before pools sends it, answering the run it took.
#[cfg(test)]
const PREVIOUS_RUN_CLAIM: &str = "with next as ( \
     select u.id as run, r.id as registration \
     from runs u \
     join runner_registrations r \
         on r.id = any($1) \
         and r.organisation = u.organisation \
         and (r.repository is null or r.repository = u.repository) \
         and u.labels <@ r.labels \
     where u.state = 'queued' \
         and not exists (select 1 from repositories d \
             where d.id = u.repository and d.deleted_at is not null) \
     order by u.id, r.id \
     limit 1 \
     for update of u skip locked) \
 update runs set state = 'running', runner = next.registration, \
     lease_expires_at = $2 + $3, deadline = $2 + runs.timeout_seconds, \
     updated_at = now(), token_hash = $4, reported_by_job = false \
 from next where runs.id = next.run \
 returning id";

/// Whether each of the previous release's claims for `registration` takes something. What they
/// took is put back.
#[cfg(test)]
async fn previous_release_claims(harness: &Harness, registration: RegistrationId) -> [bool; 2] {
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    let mut transaction = connection.begin().await.unwrap();
    let mut took = [false; 2];
    for (took, claim) in took
        .iter_mut()
        .zip([PREVIOUS_JOB_CLAIM, PREVIOUS_RUN_CLAIM])
    {
        *took = sqlx::query_scalar::<_, i64>(claim)
            .bind(vec![i64::try_from(registration.value()).unwrap()])
            .bind(0_i64)
            .bind(30_i64)
            .bind([0_u8; 32].as_slice())
            .fetch_optional(&mut *transaction)
            .await
            .unwrap()
            .is_some();
    }
    transaction.rollback().await.unwrap();
    took
}

#[cfg(test)]
fn pool(kinds: PoolKinds, least_isolation: Isolation) -> PoolRequest {
    PoolRequest {
        repositories: None,
        kinds,
        least_isolation,
    }
}

/// Queues a check's job and a run in a repository of `acme`, which `ada` administers.
#[cfg(test)]
async fn queue_a_job_and_a_run(harness: &Harness, ada: &Caller) {
    let repo = harness.repository(ada, "acme").await;
    land_checks(&repo, ada, "checks", &[check("unit")]).await;
    let run = NewRun {
        organisation: organisation("acme"),
        repository: repo.id,
        principal: ada.principal().id(),
        actor: None,
        scope: None,
        draft: "work".parse().unwrap(),
        instance: Instance::new(1),
        version: 0,
        base: None,
        command: Command::new("true").unwrap(),
        prefix: Prefix::whole(),
        add: BTreeSet::new(),
        outputs: BTreeSet::new(),
        labels: BTreeSet::new(),
        timeout: Timeout::default_timeout(),
        files: BTreeMap::new(),
        caches: BTreeMap::new(),
    };
    harness.queue.queue_run(run).await.unwrap();
}

/// Registers `runner` in `acme` under `scope`.
#[cfg(test)]
async fn register(harness: &Harness, ada: &Caller, runner: &str, scope: Scope) -> RegistrationId {
    let principal = harness.principal_id(runner).await;
    harness
        .runners()
        .register(ada, &organisation("acme"), &scope, principal, labels(&[]))
        .await
        .unwrap()
}

#[tokio::test]
async fn the_previous_release_hands_out_no_job_of_a_named_or_changed_pool() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    queue_a_job_and_a_run(&harness, &ada).await;
    let acme = organisation("acme");
    let runners = harness.runners();
    let name: PoolName = "builders".parse().unwrap();
    runners
        .create_pool(&ada, &acme, &name, pool(PoolKinds::Both, Isolation::None))
        .await
        .unwrap();

    let named = register(&harness, &ada, "named", Scope::Pool(name)).await;
    let wide = register(&harness, &ada, "wide", Scope::Organisation).await;

    assert_eq!(previous_release_claims(&harness, named).await, [false; 2]);
    // Control: a registration that names no pool is still served, until its pool's rules change.
    assert_eq!(previous_release_claims(&harness, wide).await, [true; 2]);
    let default = PoolName::organisation_wide();
    runners
        .change_pool(&ada, &acme, &default, pool(PoolKinds::Both, Isolation::Vm))
        .await
        .unwrap();
    assert_eq!(previous_release_claims(&harness, wide).await, [false; 2]);
    let joined = register(&harness, &ada, "joined", Scope::Organisation).await;
    assert_eq!(previous_release_claims(&harness, joined).await, [false; 2]);
}

#[tokio::test]
async fn a_repository_registration_keeps_its_scope_for_the_previous_release() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    queue_a_job_and_a_run(&harness, &ada).await;
    let acme = organisation("acme");
    let other = "other".parse().unwrap();
    harness
        .repositories()
        .create_repository(&ada, &acme, &other)
        .await
        .unwrap();

    let own = Scope::Repository("app".parse().unwrap());
    let own = register(&harness, &ada, "own", own).await;
    let other = register(&harness, &ada, "other", Scope::Repository(other)).await;

    assert_eq!(previous_release_claims(&harness, own).await, [true; 2]);
    assert_eq!(previous_release_claims(&harness, other).await, [false; 2]);
}

/// Waits until a statement waits for a lock on `table`.
#[cfg(test)]
async fn until_blocked_on(connection: &mut PgConnection, table: &str) {
    let blocked = async {
        while !sqlx::query_scalar::<_, bool>(
            "select exists (select 1 from pg_locks \
             where not granted and relation = $1::text::regclass)",
        )
        .bind(table)
        .fetch_one(&mut *connection)
        .await
        .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), blocked)
        .await
        .expect("the claim reached the statement that takes a row");
}

/// Whether a claim of the queue in `table` takes something where the pool's rules become `rules`
/// after the claim saw something waiting and before it takes it.
#[cfg(test)]
async fn claims_across_a_change(table: &str, rules: &str) -> bool {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    queue_a_job_and_a_run(&harness, &ada).await;
    let id = register(&harness, &ada, "bot", Scope::Organisation).await;
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    let mut transaction = connection.begin().await.unwrap();
    // Reads pass this lock and `for update` does not, so the claim stops between its two statements.
    sqlx::query(AssertSqlSafe(format!(
        "lock table {table} in exclusive mode"
    )))
    .execute(&mut *transaction)
    .await
    .unwrap();

    let statement = RunnerStatement::default();
    let token = JobTokenHash::new([0; 32]);
    let claim = async {
        if table == "jobs" {
            let job = harness.queue.claim(&[id], &statement, 0, 30, token).await;
            job.unwrap().is_some()
        } else {
            let run = harness
                .queue
                .claim_run(&[id], &statement, 0, 30, token)
                .await;
            run.unwrap().is_some()
        }
    };
    let change = async {
        until_blocked_on(&mut transaction, table).await;
        sqlx::query(AssertSqlSafe(format!("update runner_pools set {rules}")))
            .execute(&mut *transaction)
            .await
            .unwrap();
        transaction.commit().await.unwrap();
    };
    tokio::join!(claim, change).0
}

#[tokio::test]
async fn a_claim_under_way_does_not_outrun_a_change_of_its_pool() {
    for (table, other_kind) in [("jobs", "runs"), ("runs", "checks")] {
        // Control: a change that still admits the runner lets the held-up claim take the row.
        assert!(claims_across_a_change(table, "kinds = 'both'").await);
        for rules in [
            "isolation = 'vm'".to_owned(),
            format!("kinds = '{other_kind}'"),
            "repositories = '{}'".to_owned(),
        ] {
            assert!(
                !claims_across_a_change(table, &rules).await,
                "{table}: {rules}"
            );
        }
    }
}

#[tokio::test]
async fn a_registration_waits_for_its_pools_removal_and_makes_the_pool_again() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    let acme = organisation("acme");
    let default = PoolName::organisation_wide();
    let runners = harness.runners();
    let made = runners
        .create_pool(
            &ada,
            &acme,
            &default,
            pool(PoolKinds::Both, Isolation::None),
        )
        .await
        .unwrap();
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    let mut transaction = connection.begin().await.unwrap();
    sqlx::query("delete from runner_pools")
        .execute(&mut *transaction)
        .await
        .unwrap();

    let removal = async {
        // The registration waits for the transaction that removes the pool.
        let waiting = async {
            while !sqlx::query_scalar::<_, bool>(
                "select exists (select 1 from pg_locks \
                 where not granted and locktype = 'transactionid')",
            )
            .fetch_one(&mut *transaction)
            .await
            .unwrap()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), waiting)
            .await
            .expect("the registration waits for the removal");
        transaction.commit().await.unwrap();
    };
    tokio::join!(
        register(&harness, &ada, "bot", Scope::Organisation),
        removal
    );

    let pools = runners.pools(&ada, &acme).await.unwrap();
    assert_eq!(pools.len(), 1);
    assert_eq!(pools[0].name, default);
    assert_ne!(pools[0].id, made.id);
}
