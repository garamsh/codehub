use app::port::driven::checks::backlog::{
    Backlog, BacklogError, BacklogReading, PoolBacklog, QueueBacklog,
};
use sqlx::PgPool;

use crate::database::Database;
use crate::statements::Statements;

/// The backlog read from the queues of jobs and runs and from the directory outbox.
pub struct PostgresBacklog {
    pool: PgPool,
    statements: Statements,
}

impl PostgresBacklog {
    /// A backlog over `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }
}

fn backend(error: impl ToString) -> BacklogError {
    BacklogError(error.to_string())
}

type Row = (String, i64, f64);

/// A job or run is queued from the last time its row changed: nothing but entering `queued` or
/// leaving it changes a queued row.
async fn queue(
    pool: &PgPool,
    statements: Statements,
    kind: &'static str,
    sql: &'static str,
) -> Result<Vec<QueueBacklog>, BacklogError> {
    let rows = statements
        .query_as::<Row>(sql)
        .fetch_all(pool)
        .await
        .map_err(backend)?;
    rows.into_iter()
        .map(|(labels, depth, age)| {
            Ok(QueueBacklog {
                kind,
                labels,
                depth: u64::try_from(depth).map_err(backend)?,
                oldest_age_seconds: age.max(0.0),
            })
        })
        .collect()
}

/// Every runner pool with the jobs and runs queued that one of its runners may claim and those its
/// runners hold. Queued is the claim's routing (`job_queue.rs` and `runs.rs`, ADR 0080) asked of the
/// whole pool: the pool admits the job's kind and repository, the repository is not deleted, and
/// one of the pool's registrations offers every label the job asks for. The isolation a runner
/// states is left out, since every runner the pool lets claim states at least the pool's. Held is
/// what a registration of the pool has claimed and not ended: a job `running`, a run `running` or
/// `reporting`. The runs of either are found through `runs_open` (migration 0037), which holds
/// only those three states, so a pool costs no read of the ended runs.
async fn pools(pool: &PgPool, statements: Statements) -> Result<Vec<PoolBacklog>, BacklogError> {
    let rows = statements
        .query_as::<(String, String, i64, i64)>(
            "select p.organisation, p.name, \
                 (select count(*) from jobs j \
                  where j.state = 'queued' and j.organisation = p.organisation \
                  and p.kinds <> 'runs' \
                  and (p.repositories is null or j.repository = any(p.repositories)) \
                  and exists (select 1 from runner_registrations r \
                      where r.pool = p.id and j.check_labels <@ r.labels) \
                  and not exists (select 1 from repositories d \
                      where d.id = j.repository and d.deleted_at is not null)) \
                 + (select count(*) from runs u \
                  where u.state = 'queued' and u.organisation = p.organisation \
                  and p.kinds <> 'checks' \
                  and (p.repositories is null or u.repository = any(p.repositories)) \
                  and exists (select 1 from runner_registrations r \
                      where r.pool = p.id and u.labels <@ r.labels) \
                  and not exists (select 1 from repositories d \
                      where d.id = u.repository and d.deleted_at is not null)), \
                 (select count(*) from jobs j join runner_registrations r on r.id = j.runner \
                  where r.pool = p.id and j.state = 'running') \
                 + (select count(*) from runs u join runner_registrations r on r.id = u.runner \
                  where r.pool = p.id and u.state in ('running', 'reporting')) \
             from runner_pools p \
             order by p.organisation collate \"C\", p.name collate \"C\"",
        )
        .fetch_all(pool)
        .await
        .map_err(backend)?;
    rows.into_iter()
        .map(|(organisation, name, queued, held)| {
            Ok(PoolBacklog {
                organisation: organisation.parse().map_err(backend)?,
                pool: name.parse().map_err(backend)?,
                queued: u64::try_from(queued).map_err(backend)?,
                held: u64::try_from(held).map_err(backend)?,
            })
        })
        .collect()
}

#[async_trait::async_trait]
impl Backlog for PostgresBacklog {
    async fn read(&self) -> Result<BacklogReading, BacklogError> {
        let mut queues = queue(
            &self.pool,
            self.statements,
            "job",
            "select array_to_string(check_labels, ','), count(*), \
                    coalesce(extract(epoch from now() - min(updated_at)), 0)::float8 \
             from jobs where state = 'queued' group by 1 order by 1",
        )
        .await?;
        queues.extend(
            queue(
                &self.pool,
                self.statements,
                "run",
                "select array_to_string(labels, ','), count(*), \
                        coalesce(extract(epoch from now() - min(updated_at)), 0)::float8 \
                 from runs where state = 'queued' group by 1 order by 1",
            )
            .await?,
        );
        let pending = self
            .statements
            .query_scalar::<i64>("select count(*) from directory_outbox")
            .fetch_one(&self.pool)
            .await
            .map_err(backend)?;
        Ok(BacklogReading {
            queues,
            pools: pools(&self.pool, self.statements).await?,
            outbox_pending: u64::try_from(pending).map_err(backend)?,
        })
    }
}
