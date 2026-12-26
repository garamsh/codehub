//! What the backlog reads of each runner pool (ADR 0080): the queued jobs and runs one of its
//! runners may claim, by the claim's own routing, and those its runners hold.

#[cfg(test)]
pub mod common;

use std::collections::{BTreeMap, BTreeSet};

use adapter_postgres::{Database, PostgresBacklog};
use app::domain::checks::check::{Command, Timeout};
use app::domain::checks::job_token::JobTokenHash;
use app::domain::checks::pool::{Isolation, PoolKinds, PoolName, RunnerStatement};
use app::domain::checks::run::NewRun;
use app::domain::checks::runner::RegistrationId;
use app::domain::organisation::principal::Caller;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::path::Prefix;
use app::domain::workspaces::draft::Instance;
use app::port::driven::checks::backlog::Backlog;
use app::port::driven::checks::job_queue::{JobQueue, Reporter};
use app::port::driving::checks::runners::{PoolRequest, Runners, Scope};
use app::port::driving::organisation::repositories::Repositories;
use common::Harness;
use sqlx::{Connection, PgConnection};
use test_support::contract::runner_deployment::{
    RunnerDeployment, check, labels, land_checks, organisation,
};
use test_support::contract::{Deployment, Repo};

/// Creates the pool `name` in `org`, admitting `repositories` (all where `None`) and `kinds`.
#[cfg(test)]
async fn pool(
    harness: &Harness,
    admin: &Caller,
    org: &str,
    name: &str,
    repositories: Option<&[&str]>,
    kinds: PoolKinds,
) {
    let request = PoolRequest {
        repositories: repositories
            .map(|names| names.iter().map(|name| name.parse().unwrap()).collect()),
        kinds,
        least_isolation: Isolation::None,
    };
    harness
        .runners()
        .create_pool(admin, &organisation(org), &name.parse().unwrap(), request)
        .await
        .unwrap();
}

/// Registers `runner` in `org` under `scope`, offering `offered`.
#[cfg(test)]
async fn register(
    harness: &Harness,
    admin: &Caller,
    org: &str,
    runner: &str,
    scope: Scope,
    offered: &[&str],
) -> RegistrationId {
    let principal = harness.principal_id(runner).await;
    harness
        .runners()
        .register(
            admin,
            &organisation(org),
            &scope,
            principal,
            labels(offered),
        )
        .await
        .unwrap()
}

/// Queues a run in `repository` of `org` asking for `asked`.
#[cfg(test)]
async fn queue_run(
    harness: &Harness,
    caller: &Caller,
    org: &str,
    repository: RepositoryId,
    asked: &[&str],
) {
    let run = NewRun {
        organisation: organisation(org),
        repository,
        principal: caller.principal().id(),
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
        labels: labels(asked),
        timeout: Timeout::default_timeout(),
        files: BTreeMap::new(),
        caches: BTreeMap::new(),
    };
    harness.queue.queue_run(run).await.unwrap();
}

/// What the backlog reads per pool: `(organisation, pool, queued, held)`.
#[cfg(test)]
async fn read_pools(harness: &Harness) -> Vec<(String, String, u64, u64)> {
    let database = Database::connect(&harness.url(), 1).await.unwrap();
    let reading = PostgresBacklog::new(&database).read().await.unwrap();
    reading
        .pools
        .into_iter()
        .map(|pool| {
            (
                pool.organisation.as_str().to_owned(),
                pool.pool.as_str().to_owned(),
                pool.queued,
                pool.held,
            )
        })
        .collect()
}

#[tokio::test]
async fn each_pool_counts_what_its_runners_may_claim_and_what_they_hold() {
    let harness = Harness::new().await;
    let ada = harness.caller("ada").await;
    let app = harness.repository(&ada, "acme").await;
    let lib = harness
        .repositories()
        .create_repository(&ada, &organisation("acme"), &"lib".parse().unwrap())
        .await
        .unwrap();
    let lib = Repo {
        harness: &harness,
        id: lib,
    };
    let old = harness
        .repositories()
        .create_repository(&ada, &organisation("acme"), &"old".parse().unwrap())
        .await
        .unwrap();
    let old = Repo {
        harness: &harness,
        id: old,
    };
    let beta = harness.repository(&ada, "beta").await;

    // `builders` takes the checks of `app` and `old` for a runner offering `linux`; `wide` takes
    // the runs of every repository for a runner offering nothing; `idle` has no registration.
    pool(
        &harness,
        &ada,
        "acme",
        "builders",
        Some(&["app", "old"]),
        PoolKinds::Checks,
    )
    .await;
    pool(&harness, &ada, "acme", "wide", None, PoolKinds::Runs).await;
    pool(&harness, &ada, "acme", "idle", None, PoolKinds::Both).await;
    let builders = Scope::Pool("builders".parse::<PoolName>().unwrap());
    let builder = register(&harness, &ada, "acme", "builder", builders, &["linux"]).await;
    let wide = Scope::Pool("wide".parse::<PoolName>().unwrap());
    let runner = register(&harness, &ada, "acme", "runner", wide, &[]).await;
    register(&harness, &ada, "beta", "other", Scope::Organisation, &[]).await;

    // `unit` and `linux` are for `builders`; no registration offers `gpu`.
    let specs = [
        check("unit"),
        check("linux").labelled(&["linux"]),
        check("gpu").labelled(&["gpu"]),
    ];
    land_checks(&app, &ada, "checks", &specs).await;
    // A check of `lib`, which `builders` does not admit and `wide` takes no check of.
    land_checks(&lib, &ada, "checks", &[check("unit")]).await;
    // Three runs `wide` takes, and one asking for a label it does not offer.
    queue_run(&harness, &ada, "acme", lib.id, &[]).await;
    queue_run(&harness, &ada, "acme", lib.id, &[]).await;
    queue_run(&harness, &ada, "acme", lib.id, &[]).await;
    queue_run(&harness, &ada, "acme", app.id, &["linux"]).await;
    // `beta`'s check and run are its own pool's, though `wide` would admit such a run.
    land_checks(&beta, &ada, "checks", &[check("unit")]).await;
    queue_run(&harness, &ada, "beta", beta.id, &[]).await;
    // A check `builders` and a run `wide` would take, in `old`, which is then marked deleted with
    // both still queued. A deletion through the directory would cancel them, but the claim refuses
    // whatever is queued in a deleted repository, and the count follows the claim.
    land_checks(&old, &ada, "checks", &[check("unit")]).await;
    queue_run(&harness, &ada, "acme", old.id, &[]).await;
    let mut connection = PgConnection::connect(&harness.url()).await.unwrap();
    sqlx::query(
        "update repositories set deleted_at = 1 where organisation = 'acme' and name = 'old'",
    )
    .execute(&mut connection)
    .await
    .unwrap();

    let statement = RunnerStatement::default();
    let token = JobTokenHash::new([0; 32]);
    let job = harness
        .queue
        .claim(&[builder], &statement, 0, 30, token)
        .await;
    assert!(job.unwrap().is_some());
    // `wide`'s runner holds two runs: one running, and one reporting.
    let run = harness
        .queue
        .claim_run(&[runner], &statement, 0, 30, token)
        .await;
    assert!(run.unwrap().is_some());
    let reported = harness
        .queue
        .claim_run(&[runner], &statement, 0, 30, token)
        .await
        .unwrap()
        .unwrap();
    harness
        .queue
        .begin_report(reported.id, &[runner], 0, 30, Reporter::Runner)
        .await
        .unwrap();

    let expected = [
        ("acme", "builders", 1, 1),
        ("acme", "idle", 0, 0),
        ("acme", "wide", 1, 2),
        ("beta", "default", 2, 0),
    ]
    .map(|(org, pool, queued, held)| (org.to_owned(), pool.to_owned(), queued, held));
    assert_eq!(read_pools(&harness).await, expected);
}
