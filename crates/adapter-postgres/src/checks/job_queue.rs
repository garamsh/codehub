use std::collections::BTreeSet;

use app::domain::checks::job::{Heartbeat, Job, JobId, JobResult, StopReason, release_wait};
use app::domain::checks::job_token::JobTokenHash;
use app::domain::checks::pool::{InstanceName, InstanceRecord, RunnerStatement};
use app::domain::checks::run::{NewRun, Run, RunId, RunResult};
use app::domain::checks::runner::RegistrationId;
use app::domain::organisation::name::{DraftName, OrganisationName};
use app::domain::organisation::principal::PrincipalId;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::workspaces::draft::Instance;
use app::port::driven::checks::job_queue::{
    JobKind, JobQueue, JobQueueError, Referenced, Reporter, TokenClaim,
};
use sqlx::{PgConnection, PgPool};

use crate::checks::job_rows::{JobRow, job_columns, jobs, now_seconds};
use crate::checks::runs;
use crate::conversion;
use crate::database::Database;
use crate::retry;
use crate::statements::Statements;

/// The runs `referenced` reads at a time, unless [`PostgresJobQueue::reading_runs_by`] says.
const RUN_PAGE: i64 = 1000;

/// The job queue in PostgreSQL; it numbers jobs from 1 in the order they were queued, leaving
/// gaps where a queueing was undone.
///
/// A claim takes the oldest matching queued job with `for update skip locked`, so concurrent
/// claims never take one job. Only [`JobQueue::expire`] moves a job whose lease or deadline
/// passed.
pub struct PostgresJobQueue {
    pool: PgPool,
    statements: Statements,
    run_page: i64,
}

impl PostgresJobQueue {
    /// A job queue over `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
            run_page: RUN_PAGE,
        }
    }

    /// The queue reading `page` runs at a time in [`JobQueue::referenced`]; the tests make it small
    /// so that a few runs fill more than one page. A page of no runs reads one.
    #[must_use]
    pub fn reading_runs_by(self, page: u16) -> Self {
        Self {
            run_page: i64::from(page.max(1)),
            ..self
        }
    }
}

fn backend(error: impl ToString) -> JobQueueError {
    JobQueueError::Backend(error.to_string())
}

fn number(id: JobId) -> Result<i64, JobQueueError> {
    conversion::number_column(id.value(), "job").map_err(backend)
}

fn numbers(runners: &[RegistrationId]) -> Result<Vec<i64>, JobQueueError> {
    runners
        .iter()
        .map(|runner| conversion::number_column(runner.value(), "registration").map_err(backend))
        .collect()
}

/// The token hash a report is bound to; `None` for a runner's.
fn token_column(reporter: Reporter) -> Option<Vec<u8>> {
    match reporter {
        Reporter::Runner => None,
        Reporter::Job(token) => Some(token.bytes().to_vec()),
    }
}

/// Times out the running jobs whose deadline is `now` or before, and queues again those whose
/// lease lapsed before their deadline. Returns the jobs that timed out, oldest first. Rows are
/// locked in identifier order, so two expiries cannot wait on each other.
async fn expire_at(
    statements: Statements,
    connection: &mut PgConnection,
    now: i64,
) -> Result<Vec<Job>, JobQueueError> {
    let mut timed_out = statements
        .query_as::<JobRow>(concat!(
            "update jobs set state = 'timed_out', lease_expires_at = null, deadline = null, \
         updated_at = now(), ended_at = ",
            now_seconds!(),
            " \
         where id in ( \
             select id from jobs \
             where state = 'running' and least(lease_expires_at, deadline) <= $1 \
             and deadline <= $1 order by id for update) \
         returning ",
            job_columns!()
        ))
        .bind(now)
        .fetch_all(&mut *connection)
        .await
        .map_err(backend)?;
    statements
        .query(concat!(
            "update jobs set state = 'queued', runner = null, lease_expires_at = null, \
         deadline = null, updated_at = now(), started_at = null, queued_at = ",
            now_seconds!(),
            " where id in ( \
             select id from jobs \
             where state = 'running' and least(lease_expires_at, deadline) <= $1 \
             order by id for update)"
        ))
        .bind(now)
        .execute(connection)
        .await
        .map_err(backend)?;
    timed_out.sort_by_key(|row| row.id);
    jobs(timed_out)
}

#[async_trait::async_trait]
impl JobQueue for PostgresJobQueue {
    async fn claim(
        &self,
        registrations: &[RegistrationId],
        runner: &RunnerStatement,
        now: i64,
        lease: i64,
        token: JobTokenHash,
    ) -> Result<Option<Job>, JobQueueError> {
        let ids = numbers(registrations)?;
        let reached = conversion::reached_isolations(runner.isolation);
        // A plain read first: with nothing to take, the claim opens no transaction and locks no row.
        let waiting = retry::idempotent(|| async {
            self.statements
                .query_scalar::<bool>(
                    "select exists ( \
                     select 1 from jobs j \
                     join runner_registrations r \
                         on r.id = any($1) \
                         and r.organisation = j.organisation \
                         and j.check_labels <@ r.labels \
                     join runner_pools p \
                         on p.id = r.pool and p.kinds <> 'runs' and p.isolation = any($2) \
                         and (p.repositories is null or j.repository = any(p.repositories)) \
                     where j.state = 'queued' \
                     and (j.claimable_from is null or j.claimable_from <= $3) \
                     and not exists (select 1 from repositories d \
                         where d.id = j.repository and d.deleted_at is not null))",
                )
                .bind(&ids)
                .bind(&reached)
                .bind(now)
                .fetch_one(&self.pool)
                .await
        })
        .await
        .map_err(backend)?;
        if !waiting {
            return Ok(None);
        }
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let claimed = self
            .statements
            .query_as::<JobRow>(concat!(
                "with next as ( \
                 select j.id as job, r.id as registration \
                 from jobs j \
                 join runner_registrations r \
                     on r.id = any($1) \
                     and r.organisation = j.organisation \
                     and j.check_labels <@ r.labels \
                 join runner_pools p \
                     on p.id = r.pool and p.kinds <> 'runs' and p.isolation = any($5) \
                     and (p.repositories is null or j.repository = any(p.repositories)) \
                 where j.state = 'queued' \
                     and (j.claimable_from is null or j.claimable_from <= $2) \
                     and not exists (select 1 from repositories d \
                         where d.id = j.repository and d.deleted_at is not null) \
                 order by j.id, r.id \
                 limit 1 \
                 for update of j skip locked) \
             update jobs set state = 'running', runner = next.registration, \
                 lease_expires_at = $2 + $3, deadline = $2 + jobs.timeout_seconds, \
                 updated_at = now(), token_hash = $4, reported_by_job = false, \
                 runner_instance = $6, attempt = jobs.attempt + 1, started_at = ",
                now_seconds!(),
                " from next where jobs.id = next.job \
             returning ",
                job_columns!()
            ))
            .bind(ids)
            .bind(now)
            .bind(lease)
            .bind(token.bytes().as_slice())
            .bind(reached)
            .bind(runner.instance.as_ref().map(InstanceName::as_str))
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?;
        transaction.commit().await.map_err(backend)?;
        claimed.map(JobRow::job).transpose()
    }

    async fn heartbeat(
        &self,
        job: JobId,
        runners: &[RegistrationId],
        now: i64,
        lease: i64,
    ) -> Result<Heartbeat, JobQueueError> {
        let id = number(job)?;
        let runners = numbers(runners)?;
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let extended = self
            .statements
            .query(
                "update jobs set lease_expires_at = $3 + $4, updated_at = now() \
             where id = $1 and state = 'running' and runner = any($2) and deadline > $3",
            )
            .bind(id)
            .bind(&runners)
            .bind(now)
            .bind(lease)
            .execute(&mut *transaction)
            .await
            .map_err(backend)?
            .rows_affected();
        let stopped = if extended == 1 {
            None
        } else {
            self.statements
                .query_scalar::<String>(
                    "select case when state = 'running' and deadline <= $3 then 'timed_out' \
                 when state in ('passed', 'failed') and reported_by_job then 'ended' \
                 else state end from jobs where id = $1 and runner = any($2)",
                )
                .bind(id)
                .bind(&runners)
                .bind(now)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(backend)?
        };
        transaction.commit().await.map_err(backend)?;
        match (extended, stopped.as_deref()) {
            (1, _) => Ok(Heartbeat::Continue),
            (_, Some("ended")) => Ok(Heartbeat::Ended),
            (_, Some("cancelled")) => Ok(Heartbeat::Stop(StopReason::Cancelled)),
            (_, Some("timed_out")) => Ok(Heartbeat::Stop(StopReason::TimedOut)),
            _ => Err(JobQueueError::NotFound(job)),
        }
    }

    async fn running(&self, job: JobId, runners: &[RegistrationId]) -> Result<Job, JobQueueError> {
        self.statements
            .query_as::<JobRow>(concat!(
                "select ",
                job_columns!(),
                " from jobs where id = $1 and state = 'running' and runner = any($2)"
            ))
            .bind(number(job)?)
            .bind(numbers(runners)?)
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?
            .ok_or(JobQueueError::NotFound(job))?
            .job()
    }

    async fn complete(
        &self,
        job: JobId,
        runners: &[RegistrationId],
        result: JobResult,
        output_tree: Address,
        reporter: Reporter,
    ) -> Result<Job, JobQueueError> {
        self.statements
            .query_as::<JobRow>(concat!(
                "update jobs set state = $3, exit_code = $4, output = $5, output_tree = $6, \
             lease_expires_at = null, deadline = null, updated_at = now(), ended_at = ",
                now_seconds!(),
                ", reported_by_job = $7::bytea is not null \
             where id = $1 and state = 'running' and runner = any($2) \
             and ($7::bytea is null or token_hash = $7) \
             returning ",
                job_columns!()
            ))
            .bind(number(job)?)
            .bind(numbers(runners)?)
            .bind(conversion::state_column(result.outcome.state()))
            .bind(result.exit_code)
            .bind(result.output)
            .bind(output_tree.digest().as_slice())
            .bind(token_column(reporter))
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?
            .ok_or(JobQueueError::NotFound(job))?
            .job()
    }

    async fn cancel(
        &self,
        organisation: &OrganisationName,
        job: JobId,
    ) -> Result<Job, JobQueueError> {
        let id = number(job)?;
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let cancelled = self
            .statements
            .query_as::<JobRow>(concat!(
                "update jobs set state = 'cancelled', lease_expires_at = null, deadline = null, \
             updated_at = now(), ended_at = ",
                now_seconds!(),
                " \
             where id = $1 and organisation = $2 and state in ('waiting', 'queued', 'running') \
             returning ",
                job_columns!()
            ))
            .bind(id)
            .bind(organisation.as_str())
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?;
        let Some(cancelled) = cancelled else {
            let exists = self
                .statements
                .query_scalar::<bool>(
                    "select exists (select 1 from jobs where id = $1 and organisation = $2)",
                )
                .bind(id)
                .bind(organisation.as_str())
                .fetch_one(&mut *transaction)
                .await
                .map_err(backend)?;
            return Err(if exists {
                JobQueueError::Finished(job)
            } else {
                JobQueueError::NotFound(job)
            });
        };
        transaction.commit().await.map_err(backend)?;
        cancelled.job()
    }

    async fn queue_run(&self, run: NewRun) -> Result<Run, JobQueueError> {
        runs::queue(&self.pool, self.statements, run).await
    }

    async fn run(&self, run: RunId) -> Result<Run, JobQueueError> {
        runs::find(&self.pool, self.statements, run).await
    }

    async fn cancel_run(&self, run: RunId) -> Result<Run, JobQueueError> {
        runs::cancel(&self.pool, self.statements, run).await
    }

    async fn claim_run(
        &self,
        registrations: &[RegistrationId],
        runner: &RunnerStatement,
        now: i64,
        lease: i64,
        token: JobTokenHash,
    ) -> Result<Option<Run>, JobQueueError> {
        runs::claim(
            &self.pool,
            self.statements,
            registrations,
            runner,
            now,
            lease,
            token,
        )
        .await
    }

    async fn heartbeat_run(
        &self,
        run: RunId,
        runners: &[RegistrationId],
        now: i64,
        lease: i64,
    ) -> Result<Heartbeat, JobQueueError> {
        runs::heartbeat(&self.pool, self.statements, run, runners, now, lease).await
    }

    async fn held_run(&self, run: RunId, runners: &[RegistrationId]) -> Result<Run, JobQueueError> {
        runs::held(&self.pool, self.statements, run, runners).await
    }

    async fn begin_report(
        &self,
        run: RunId,
        runners: &[RegistrationId],
        now: i64,
        lease: i64,
        reporter: Reporter,
    ) -> Result<Run, JobQueueError> {
        let token = token_column(reporter);
        runs::begin_report(&self.pool, self.statements, run, runners, now, lease, token).await
    }

    async fn complete_run(
        &self,
        run: RunId,
        runners: &[RegistrationId],
        result: RunResult,
    ) -> Result<Run, JobQueueError> {
        runs::complete(&self.pool, self.statements, run, runners, result).await
    }

    async fn token_claim(&self, job: JobId, now: i64) -> Result<Option<TokenClaim>, JobQueueError> {
        let id = number(job)?;
        let found = retry::idempotent(|| async {
            self.statements
                .query_as::<(Option<i32>, i64, Vec<u8>)>(
                    "select attempt, runner, token_hash from jobs \
                     where id = $1 and state = 'running' and lease_expires_at > $2 \
                     and deadline > $2 and token_hash is not null \
                     union all \
                     select null, runner, token_hash from runs \
                     where id = $1 and state = 'running' and lease_expires_at > $2 \
                     and deadline > $2 and token_hash is not null",
                )
                .bind(id)
                .bind(now)
                .fetch_optional(&self.pool)
                .await
        })
        .await
        .map_err(backend)?;
        found
            .map(|(attempt, runner, hash)| {
                // A run's row has no count of its claims; a check's always has one.
                let kind = match attempt {
                    Some(attempt) => JobKind::Check {
                        attempt: u32::try_from(attempt).map_err(backend)?,
                    },
                    None => JobKind::Run,
                };
                Ok(TokenClaim {
                    kind,
                    runner: conversion::registration(runner).map_err(backend)?,
                    token: JobTokenHash::new(hash.try_into().map_err(|_| {
                        backend("a stored job token hash is not 32 bytes".to_owned())
                    })?),
                })
            })
            .transpose()
    }

    async fn attend(
        &self,
        registrations: &[RegistrationId],
        instance: &InstanceName,
        now: i64,
    ) -> Result<(), JobQueueError> {
        // A waiting claim asks many times a second; a row already at `now` is left alone.
        self.statements
            .query(
                "insert into runner_instances (registration, name, seen_at) \
                 select r.id, $2, $3 from runner_registrations r where r.id = any($1) \
                 order by r.id \
                 on conflict (registration, name) do update set seen_at = excluded.seen_at \
                 where runner_instances.seen_at < excluded.seen_at",
            )
            .bind(numbers(registrations)?)
            .bind(instance.as_str())
            .bind(now)
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn touch(
        &self,
        job: JobId,
        registrations: &[RegistrationId],
        now: i64,
    ) -> Result<(), JobQueueError> {
        self.statements
            .query(
                "update runner_instances i set seen_at = $3 \
                 from ( \
                     select runner, runner_instance from jobs where id = $1 and runner = any($2) \
                     union all \
                     select runner, runner_instance from runs where id = $1 and runner = any($2) \
                 ) held \
                 where i.registration = held.runner and i.name = held.runner_instance \
                 and i.seen_at < $3",
            )
            .bind(number(job)?)
            .bind(numbers(registrations)?)
            .bind(now)
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn instances(
        &self,
        registrations: &[RegistrationId],
    ) -> Result<Vec<InstanceRecord>, JobQueueError> {
        self.statements
            .query_as::<(i64, String, i64, Vec<i64>)>(
                "select i.registration, i.name, i.seen_at, array( \
                     select id from jobs \
                     where runner = i.registration and runner_instance = i.name and state = 'running' \
                     union all \
                     select id from runs \
                     where runner = i.registration and runner_instance = i.name \
                     and state in ('running', 'reporting') \
                     order by id) \
                 from runner_instances i where i.registration = any($1) \
                 order by i.registration, i.name collate \"C\"",
            )
            .bind(numbers(registrations)?)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?
            .into_iter()
            .map(|(registration, name, seen_at, holds)| {
                Ok(InstanceRecord {
                    registration: conversion::registration(registration).map_err(backend)?,
                    name: name.parse().map_err(backend)?,
                    seen_at,
                    holds: holds
                        .into_iter()
                        .map(|id| conversion::job(id).map_err(backend))
                        .collect::<Result<_, JobQueueError>>()?,
                })
            })
            .collect()
    }

    async fn release(
        &self,
        job: JobId,
        runners: &[RegistrationId],
        now: i64,
    ) -> Result<(), JobQueueError> {
        let id = number(job)?;
        let runners = numbers(runners)?;
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let releases = self
            .statements
            .query_scalar::<i32>(concat!(
                "update jobs set state = 'queued', runner = null, lease_expires_at = null, \
                 deadline = null, updated_at = now(), releases = releases + 1, \
                 started_at = null, queued_at = ",
                now_seconds!(),
                " where id = $1 and state = 'running' and runner = any($2) \
                 returning releases"
            ))
            .bind(id)
            .bind(&runners)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?;
        let released = if let Some(releases) = releases {
            let wait = release_wait(u32::try_from(releases).unwrap_or(u32::MAX));
            self.statements
                .query("update jobs set claimable_from = $2 where id = $1")
                .bind(id)
                .bind(now.saturating_add(wait))
                .execute(&mut *transaction)
                .await
                .map_err(backend)?;
            true
        } else {
            self.statements
                .query(
                    "update runs set state = 'queued', runner = null, lease_expires_at = null, \
                     deadline = null, updated_at = now() \
                     where id = $1 and state = 'running' and runner = any($2)",
                )
                .bind(id)
                .bind(&runners)
                .execute(&mut *transaction)
                .await
                .map_err(backend)?
                .rows_affected()
                > 0
        };
        transaction.commit().await.map_err(backend)?;
        if !released {
            return Err(JobQueueError::NotFound(job));
        }
        Ok(())
    }

    async fn held_among(
        &self,
        jobs: &[JobId],
        organisations: &[OrganisationName],
    ) -> Result<Vec<JobId>, JobQueueError> {
        // A number no column can hold names no job.
        let ids: Vec<i64> = jobs
            .iter()
            .filter_map(|job| i64::try_from(job.value()).ok())
            .collect();
        let organisations: Vec<&str> = organisations.iter().map(OrganisationName::as_str).collect();
        self.statements
            .query_scalar::<i64>(
                "select id from jobs \
                 where id = any($1) and organisation = any($2) and state = 'running' \
                 union all \
                 select id from runs \
                 where id = any($1) and organisation = any($2) \
                 and state in ('running', 'reporting')",
            )
            .bind(ids)
            .bind(organisations)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?
            .into_iter()
            .map(|id| conversion::job(id).map_err(backend))
            .collect()
    }

    async fn expire_runs(&self, now: i64) -> Result<(), JobQueueError> {
        runs::expire(&self.pool, self.statements, now).await
    }

    async fn latest_run(
        &self,
        repository: RepositoryId,
        principal: PrincipalId,
        draft: &DraftName,
        instance: Instance,
    ) -> Result<Option<Run>, JobQueueError> {
        runs::latest(
            &self.pool,
            self.statements,
            repository,
            principal,
            draft,
            instance,
        )
        .await
    }

    async fn open_runs(
        &self,
        repository: RepositoryId,
        principal: PrincipalId,
        draft: &DraftName,
        instance: Instance,
    ) -> Result<Vec<RunId>, JobQueueError> {
        runs::open(
            &self.pool,
            self.statements,
            repository,
            principal,
            draft,
            instance,
        )
        .await
    }

    async fn expire(&self, now: i64) -> Result<Vec<Job>, JobQueueError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let timed_out = expire_at(self.statements, &mut transaction, now).await?;
        transaction.commit().await.map_err(backend)?;
        Ok(timed_out)
    }

    async fn referenced(&self, repository: RepositoryId) -> Result<Referenced, JobQueueError> {
        let repository = conversion::repository_column(repository).map_err(backend)?;
        let address = |bytes: Vec<u8>| conversion::address(bytes).map_err(backend);
        let outputs = self
            .statements
            .query_scalar::<Vec<u8>>(
                "select distinct output_tree from jobs \
                 where repository = $1 and output_tree is not null",
            )
            .bind(repository)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        let mut trees = BTreeSet::new();
        let mut streams = BTreeSet::new();
        let mut files = BTreeSet::new();
        for tree in outputs {
            trees.insert(address(tree)?);
        }
        // A page of runs at a time, each page's objects told once: runs of one workspace send the
        // same files again and again, and every run of a repository may be many.
        let mut after = i64::MIN;
        loop {
            let last = self
                .statements
                .query_scalar::<Option<i64>>(
                    "select max(id) from (select id from runs \
                     where repository = $1 and id > $2 order by id limit $3) page",
                )
                .bind(repository)
                .bind(after)
                .bind(self.run_page)
                .fetch_one(&self.pool)
                .await
                .map_err(backend)?;
            let Some(last) = last else {
                break;
            };
            let rows = self
                .statements
                .query_as::<(String, Vec<u8>)>(
                    "with page as (select * from runs \
                         where repository = $1 and id > $2 and id <= $3) \
                     select 'tree', tree from page, unnest(page.cache_trees) tree \
                     union select 'tree', output_tree from page where output_tree is not null \
                     union select 'stream', stdout_address from page \
                         where stdout_address is not null \
                     union select 'stream', stderr_address from page \
                         where stderr_address is not null \
                     union select file.kind, file.content \
                         from page, unnest(page.file_kinds, page.file_contents) file(kind, content) \
                     union select change.kind, change.content \
                         from page, unnest(page.change_kinds, page.change_contents) \
                             change(kind, content) \
                         where change.kind <> 'deleted'",
                )
                .bind(repository)
                .bind(after)
                .bind(last)
                .fetch_all(&self.pool)
                .await
                .map_err(backend)?;
            for (kind, content) in rows {
                match kind.as_str() {
                    "tree" => {
                        trees.insert(address(content)?);
                    }
                    "stream" => {
                        streams.insert(address(content)?);
                    }
                    // A deletion's content is empty, and is left out above.
                    _ => {
                        files.insert((kind, content));
                    }
                }
            }
            after = last;
        }
        Ok(Referenced {
            trees: trees.into_iter().collect(),
            files: files
                .into_iter()
                .map(|(kind, content)| conversion::file(&kind, address(content)?).map_err(backend))
                .collect::<Result<_, _>>()?,
            objects: streams.into_iter().collect(),
        })
    }
}
