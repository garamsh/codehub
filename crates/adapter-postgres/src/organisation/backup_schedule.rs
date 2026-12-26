use app::domain::organisation::repository::RepositoryId;
use app::port::driven::organisation::backup_schedule::{
    BackupClaim, BackupSchedule, BackupScheduleError, Standing,
};
use app::port::driven::organisation::directory_purge::ClaimToken;
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The backup schedule in PostgreSQL: a row of `repository_backups` for each layout (migration
/// 0038); or the collection schedule, a row of `repository_collections` for each repository
/// (migration 0039), whose claims, leases and standings are the same. A visible repository
/// without a row gets one when a worker next asks for a claim, due at once.
pub struct PostgresBackupSchedule {
    pool: PgPool,
    statements: Statements,
    queries: &'static Queries,
}

/// The statements of one schedule's table.
struct Queries {
    schedule_new: &'static str,
    claim: &'static str,
    claim_repository: &'static str,
    renew: &'static str,
    finish: &'static str,
    forget: &'static str,
}

impl PostgresBackupSchedule {
    /// The backup schedule of the repositories in `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
            queries: &BACKUPS,
        }
    }

    /// The collection schedule of the repositories in `database` (ADR 0083).
    #[must_use]
    pub fn collections(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
            queries: &COLLECTIONS,
        }
    }

    async fn schedule_new(&self) -> Result<(), BackupScheduleError> {
        self.statements
            .query(self.queries.schedule_new)
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }
}

/// The statements of the schedule kept in `$table`.
macro_rules! queries {
    ($table:literal) => {
        Queries {
            // Gives every visible repository that has no row one, due at once.
            schedule_new: concat!(
                "insert into ",
                $table,
                " (repository_id, due_at) \
                 select r.id, -9223372036854775808 \
                 from repositories r join organisations o on o.name = r.organisation \
                 where not r.hidden and r.deleted_at is null and o.deleted_at is null \
                     and not exists (select 1 from ",
                $table,
                " b where b.repository_id = r.id) \
                 on conflict (repository_id) do nothing"
            ),
            // Claims the longest due row that no unlapsed claim holds, passing over a hidden
            // repository's, and says where its repository stands.
            claim: concat!(
                "with claimed as (update ",
                $table,
                " set claim = nextval('backup_claims'), lease_expires_at = $2 \
                 where repository_id = (select b.repository_id from ",
                $table,
                " b left join repositories r on r.id = b.repository_id \
                     where b.due_at <= $1 and coalesce(b.lease_expires_at, $1) <= $1 \
                         and not coalesce(r.hidden, false) \
                     order by b.due_at, b.repository_id \
                     limit 1 for update of b skip locked) ",
                standing!()
            ),
            // Claims the row of the repository `$3`, due or not, where no unlapsed claim holds it
            // and the repository is not hidden.
            claim_repository: concat!(
                "with claimed as (update ",
                $table,
                " b set claim = nextval('backup_claims'), lease_expires_at = $2 \
                 where b.repository_id = $3 and coalesce(b.lease_expires_at, $1) <= $1 \
                     and not exists (select 1 from repositories r \
                         where r.id = b.repository_id and r.hidden) ",
                standing!()
            ),
            renew: concat!(
                "update ",
                $table,
                " set lease_expires_at = $3 \
                 where repository_id = $1 and claim = $2 and lease_expires_at > $4"
            ),
            finish: concat!(
                "update ",
                $table,
                " set due_at = $3, claim = null, lease_expires_at = null \
                 where repository_id = $1 and claim = $2"
            ),
            // A row whose repository came back stays: it is still that repository's.
            forget: concat!(
                "delete from ",
                $table,
                " where repository_id = $1 and claim = $2 \
                     and not exists (select 1 from repositories where id = $1)"
            ),
        }
    };
}

/// The end of a claim's statement: where the repository of the claimed row stands.
macro_rules! standing {
    () => {
        "returning repository_id, claim) \
         select c.repository_id, c.claim, r.id is null, \
             coalesce(r.deleted_at is not null or o.deleted_at is not null, false) \
         from claimed c left join repositories r on r.id = c.repository_id \
             left join organisations o on o.name = r.organisation"
    };
}

static BACKUPS: Queries = queries!("repository_backups");
static COLLECTIONS: Queries = queries!("repository_collections");

fn backend(error: impl ToString) -> BackupScheduleError {
    BackupScheduleError(error.to_string())
}

fn token(stored: i64) -> Result<ClaimToken, BackupScheduleError> {
    u64::try_from(stored)
        .map(ClaimToken::new)
        .map_err(|_| backend(format!("a stored backup claim {stored} is negative")))
}

/// The claim a row of a claim's statement describes.
fn claim(
    (id, claimed, gone, deleted): (i64, i64, bool, bool),
) -> Result<BackupClaim, BackupScheduleError> {
    Ok(BackupClaim {
        repository: conversion::repository(id).map_err(backend)?,
        token: token(claimed)?,
        standing: if gone {
            Standing::Gone
        } else if deleted {
            Standing::Deleted
        } else {
            Standing::Live
        },
    })
}

fn columns(claim: &BackupClaim) -> Result<(i64, i64), BackupScheduleError> {
    Ok((
        conversion::repository_column(claim.repository).map_err(backend)?,
        conversion::number_column(claim.token.value(), "backup claim").map_err(backend)?,
    ))
}

#[async_trait::async_trait]
impl BackupSchedule for PostgresBackupSchedule {
    async fn claim(
        &self,
        now: i64,
        lease: i64,
    ) -> Result<Option<BackupClaim>, BackupScheduleError> {
        self.schedule_new().await?;
        let claimed = self
            .statements
            .query_as::<(i64, i64, bool, bool)>(self.queries.claim)
            .bind(now)
            .bind(now.saturating_add(lease))
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?;
        claimed.map(claim).transpose()
    }

    async fn claim_repository(
        &self,
        repository: RepositoryId,
        now: i64,
        lease: i64,
    ) -> Result<Option<BackupClaim>, BackupScheduleError> {
        self.schedule_new().await?;
        let claimed = self
            .statements
            .query_as::<(i64, i64, bool, bool)>(self.queries.claim_repository)
            .bind(now)
            .bind(now.saturating_add(lease))
            .bind(conversion::repository_column(repository).map_err(backend)?)
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?;
        claimed.map(claim).transpose()
    }

    async fn renew(
        &self,
        claim: &BackupClaim,
        now: i64,
        lease: i64,
    ) -> Result<bool, BackupScheduleError> {
        let (repository, token) = columns(claim)?;
        let renewed = self
            .statements
            .query(self.queries.renew)
            .bind(repository)
            .bind(token)
            .bind(now.saturating_add(lease))
            .bind(now)
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        Ok(renewed > 0)
    }

    async fn finish(&self, claim: &BackupClaim, next: i64) -> Result<(), BackupScheduleError> {
        let (repository, token) = columns(claim)?;
        self.statements
            .query(self.queries.finish)
            .bind(repository)
            .bind(token)
            .bind(next)
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn forget(&self, claim: &BackupClaim) -> Result<(), BackupScheduleError> {
        let (repository, token) = columns(claim)?;
        self.statements
            .query(self.queries.forget)
            .bind(repository)
            .bind(token)
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn installation(&self) -> Result<String, BackupScheduleError> {
        self.statements
            .query_scalar::<String>("select id from installation")
            .fetch_one(&self.pool)
            .await
            .map_err(backend)
    }
}
