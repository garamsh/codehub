use app::domain::checks::check::CheckKey;
use app::domain::checks::job::{Job, JobId, JobState, NewJob, Resolution};
use app::domain::checks::revert::Revert;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::port::driven::checks::check_planning::{CheckPlanning, CheckPlanningError};
use app::port::driven::checks::unstated_jobs::{UnstatedJobs, UnstatedJobsError};
use sqlx::{PgConnection, PgPool};

use crate::checks::job_rows::{JobRow, job_columns, jobs, now_seconds};
use crate::conversion;
use crate::database::Database;
use crate::retry;
use crate::statements::Statements;

/// The check planning in PostgreSQL, over `jobs`, the table [`crate::PostgresJobQueue`] hands to
/// runners; jobs are numbered from 1 in the order they were recorded, leaving gaps where a
/// recording was undone.
pub struct PostgresCheckPlanning {
    pool: PgPool,
    statements: Statements,
}

impl PostgresCheckPlanning {
    /// A check planning over `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }
}

fn backend(error: impl ToString) -> CheckPlanningError {
    CheckPlanningError::Backend(error.to_string())
}

fn unstated(error: impl ToString) -> UnstatedJobsError {
    UnstatedJobsError::Backend(error.to_string())
}

fn number(id: JobId) -> Result<i64, CheckPlanningError> {
    conversion::number_column(id.value(), "job").map_err(backend)
}

/// Inserts `job`, or returns the row its check already has in its changeset, unchanged.
async fn insert(
    statements: Statements,
    connection: &mut PgConnection,
    job: NewJob,
    state: JobState,
    output: Vec<u8>,
) -> Result<JobRow, CheckPlanningError> {
    let repository = conversion::repository_column(job.repository).map_err(backend)?;
    let timeout =
        conversion::number_column(job.check.timeout.seconds(), "timeout").map_err(backend)?;
    statements
        .query_as::<JobRow>(concat!(
            "insert into jobs (organisation, repository, changeset, check_name, command, \
         check_labels, blocking, timeout_seconds, folder, inputs, needs, outputs, caches, \
         state, output, ended_at) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, \
         case when $14 = 'failed' then ",
            now_seconds!(),
            " end) \
         on conflict (repository, changeset, folder, check_name) \
         do update set check_name = excluded.check_name returning ",
            job_columns!()
        ))
        .bind(job.organisation.as_str())
        .bind(repository)
        .bind(job.changeset.digest().as_slice())
        .bind(job.check.name.as_str())
        .bind(job.check.command.as_str())
        .bind(conversion::labels_column(&job.check.labels))
        .bind(job.check.blocking)
        .bind(timeout)
        .bind(conversion::prefix_column(&job.check.folder))
        .bind(conversion::texts(&job.check.inputs))
        .bind(conversion::texts(&job.check.needs))
        .bind(conversion::path_columns(&job.check.outputs))
        .bind(conversion::path_columns(&job.check.caches))
        .bind(conversion::state_column(state))
        .bind(output)
        .fetch_one(connection)
        .await
        .map_err(backend)
}

#[async_trait::async_trait]
impl UnstatedJobs for PostgresCheckPlanning {
    async fn unstated(
        &self,
        after: Option<JobId>,
        limit: usize,
    ) -> Result<Vec<Job>, UnstatedJobsError> {
        // The states are written out, as the partial index names them.
        let rows = self
            .statements
            .query_as::<JobRow>(concat!(
                "select ",
                job_columns!(),
                " from jobs where not stated \
                     and state in ('passed', 'failed', 'timed_out', 'cancelled', 'cached') \
                     and id > $1 order by id limit $2"
            ))
            .bind(
                after
                    .map(number)
                    .transpose()
                    .map_err(unstated)?
                    .unwrap_or(0),
            )
            .bind(i64::try_from(limit).map_err(unstated)?)
            .fetch_all(&self.pool)
            .await
            .map_err(unstated)?;
        jobs::<CheckPlanningError>(rows).map_err(unstated)
    }

    async fn stated(&self, job: JobId) -> Result<(), UnstatedJobsError> {
        self.statements
            .query("update jobs set stated = true where id = $1")
            .bind(number(job).map_err(unstated)?)
            .execute(&self.pool)
            .await
            .map_err(unstated)?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl CheckPlanning for PostgresCheckPlanning {
    async fn queue(&self, new: Vec<NewJob>) -> Result<Vec<JobId>, CheckPlanningError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let mut ids = Vec::with_capacity(new.len());
        for job in new {
            let row = insert(
                self.statements,
                &mut transaction,
                job,
                JobState::Waiting,
                Vec::new(),
            )
            .await?;
            ids.push(conversion::job(row.id).map_err(backend)?);
        }
        transaction.commit().await.map_err(backend)?;
        Ok(ids)
    }

    async fn resolve(
        &self,
        job: JobId,
        resolution: Resolution,
    ) -> Result<bool, CheckPlanningError> {
        let id = number(job)?;
        let (state, key, output_tree) = match resolution {
            Resolution::Queue { key } => (
                JobState::Queued,
                Some(key.address().digest().to_vec()),
                None,
            ),
            Resolution::Cache { key, output_tree } => (
                JobState::Cached,
                Some(key.address().digest().to_vec()),
                Some(output_tree.digest().to_vec()),
            ),
            Resolution::Skip => (JobState::Skipped, None, None),
        };
        let resolved = self
            .statements
            .query(concat!(
                "update jobs set state = $2, check_key = $3, output_tree = $4, updated_at = now(), \
             queued_at = case when $2 = 'queued' then ",
                now_seconds!(),
                " end, ended_at = case when $2 <> 'queued' then ",
                now_seconds!(),
                " end where id = $1 and state = 'waiting'"
            ))
            .bind(id)
            .bind(conversion::state_column(state))
            .bind(key)
            .bind(output_tree)
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        if resolved == 1 {
            return Ok(true);
        }
        let exists = self
            .statements
            .query_scalar::<bool>("select exists (select 1 from jobs where id = $1)")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .map_err(backend)?;
        if exists {
            Ok(false)
        } else {
            Err(CheckPlanningError::NotFound(job))
        }
    }

    async fn passed_with_key(
        &self,
        repository: RepositoryId,
        key: CheckKey,
    ) -> Result<Option<Address>, CheckPlanningError> {
        self.statements
            .query_scalar::<Option<Vec<u8>>>(
                "select output_tree from jobs \
             where repository = $1 and check_key = $2 and state = 'passed' \
             order by id limit 1",
            )
            .bind(conversion::repository_column(repository).map_err(backend)?)
            .bind(key.address().digest().as_slice())
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?
            .flatten()
            .map(conversion::address)
            .transpose()
            .map_err(backend)
    }

    async fn record_failed(&self, job: NewJob, output: Vec<u8>) -> Result<Job, CheckPlanningError> {
        let mut connection = self.pool.acquire().await.map_err(backend)?;
        insert(
            self.statements,
            &mut connection,
            job,
            JobState::Failed,
            output,
        )
        .await?
        .job()
    }

    async fn reserve_revert(&self, job: JobId) -> Result<bool, CheckPlanningError> {
        let id = number(job)?;
        // Not idempotent in its answer: run again after an unknown outcome it would say the
        // reservation was already held.
        let reserved = retry::definite(|| async {
            self.statements
                .query(
                    "insert into revert_reservations (repository, changeset, job) \
                 select repository, changeset, id from jobs where id = $1 on conflict do nothing",
                )
                .bind(id)
                .execute(&self.pool)
                .await
        })
        .await
        .map_err(backend)?
        .rows_affected();
        if reserved == 1 {
            return Ok(true);
        }
        let exists = self
            .statements
            .query_scalar::<bool>("select exists (select 1 from jobs where id = $1)")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .map_err(backend)?;
        if exists {
            Ok(false)
        } else {
            Err(CheckPlanningError::NotFound(job))
        }
    }

    async fn record_revert(&self, job: JobId, revert: Revert) -> Result<Job, CheckPlanningError> {
        let columns = conversion::revert_columns(&revert);
        self.statements
            .query_as::<JobRow>(concat!(
                "update jobs set revert_landed = $2, revert_conflicts = $3, revert_failed = $4, \
             updated_at = now() where id = $1 returning ",
                job_columns!()
            ))
            .bind(number(job)?)
            .bind(columns.landed)
            .bind(columns.conflicts)
            .bind(columns.failed)
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?
            .ok_or(CheckPlanningError::NotFound(job))?
            .job()
    }

    async fn of_changeset(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<Vec<Job>, CheckPlanningError> {
        let rows = self
            .statements
            .query_as::<JobRow>(concat!(
                "select ",
                job_columns!(),
                " from jobs where repository = $1 and changeset = $2 order by id"
            ))
            .bind(conversion::repository_column(repository).map_err(backend)?)
            .bind(changeset.digest().as_slice())
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        jobs(rows)
    }
}
