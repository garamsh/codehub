use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::port::driven::checks::check_positions::{Behind, CheckPositions, CheckPositionsError};
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The positions checks are planned to, over the refs [`crate::PostgresChangesetLog`] keeps.
pub struct PostgresCheckPositions {
    pool: PgPool,
    statements: Statements,
}

impl PostgresCheckPositions {
    /// The positions of `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }
}

fn backend(error: impl ToString) -> CheckPositionsError {
    CheckPositionsError::Backend(error.to_string())
}

fn column(repository: RepositoryId) -> Result<i64, CheckPositionsError> {
    conversion::repository_column(repository).map_err(backend)
}

#[async_trait::async_trait]
impl CheckPositions for PostgresCheckPositions {
    async fn claim(&self, now: i64, lease: i64) -> Result<Option<Behind>, CheckPositionsError> {
        self.statements
            .query_as::<(i64, Option<Vec<u8>>, Vec<u8>)>(
                "with due as ( \
                     select r.repository, r.target from refs r \
                     join repositories p on p.id = r.repository \
                         and p.deleted_at is null and not p.hidden \
                     left join check_positions c on c.repository = r.repository \
                     where r.name = 'main' and c.planned is distinct from r.target \
                         and coalesce(c.lease_expires_at, $1) <= $1 \
                     order by coalesce(c.served_at, 0), r.repository limit 1), \
                 claimed as ( \
                     insert into check_positions as c (repository, lease_expires_at, served_at) \
                     select repository, $1 + $2, $1 from due \
                     on conflict (repository) do update \
                         set lease_expires_at = excluded.lease_expires_at, \
                             served_at = excluded.served_at \
                         where coalesce(c.lease_expires_at, $1) <= $1 \
                     returning repository, planned) \
                 select claimed.repository, claimed.planned, due.target \
                 from claimed join due using (repository)",
            )
            .bind(now)
            .bind(lease)
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?
            .map(|(repository, planned, main)| {
                Ok(Behind {
                    repository: conversion::repository(repository).map_err(backend)?,
                    planned: planned
                        .map(conversion::address)
                        .transpose()
                        .map_err(backend)?,
                    main: conversion::address(main).map_err(backend)?,
                })
            })
            .transpose()
    }

    async fn advance(
        &self,
        repository: RepositoryId,
        expected: Option<Address>,
        planned: Address,
        ledger_position: Option<i64>,
        lease_expires_at: i64,
    ) -> Result<bool, CheckPositionsError> {
        let moved = self
            .statements
            .query(
                "update check_positions \
                 set planned = $3, ledger_position = $4, lease_expires_at = $5 \
                 where repository = $1 and planned is not distinct from $2",
            )
            .bind(column(repository)?)
            .bind(expected.map(|expected| expected.digest().to_vec()))
            .bind(planned.digest().as_slice())
            .bind(ledger_position)
            .bind(lease_expires_at)
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(moved.rows_affected() == 1)
    }

    async fn planned(
        &self,
        repository: RepositoryId,
    ) -> Result<Option<Address>, CheckPositionsError> {
        self.statements
            .query_as::<(Option<Vec<u8>>,)>(
                "select planned from check_positions where repository = $1",
            )
            .bind(column(repository)?)
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?
            .and_then(|(planned,)| planned)
            .map(|planned| conversion::address(planned).map_err(backend))
            .transpose()
    }

    async fn release(&self, repository: RepositoryId) -> Result<(), CheckPositionsError> {
        self.statements
            .query("update check_positions set lease_expires_at = null where repository = $1")
            .bind(column(repository)?)
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }
}
