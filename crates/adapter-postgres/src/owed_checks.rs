use app::port::driven::checks::owed_checks::{OwedCheck, OwedChecks, OwedChecksError};
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The owed checks over the table [`crate::PostgresChangesetLog`] writes.
pub struct PostgresOwedChecks {
    pool: PgPool,
    statements: Statements,
}

impl PostgresOwedChecks {
    /// The owed checks of `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }
}

fn backend(error: impl ToString) -> OwedChecksError {
    OwedChecksError::Backend(error.to_string())
}

#[async_trait::async_trait]
impl OwedChecks for PostgresOwedChecks {
    async fn claim(
        &self,
        now: i64,
        written_before: i64,
        lease: i64,
    ) -> Result<Option<OwedCheck>, OwedChecksError> {
        self.statements
            .query_as::<(i64, Vec<u8>)>(
                "update owed_checks set lease_expires_at = $1 + $3 \
             where (repository, changeset) = ( \
                 select repository, changeset from owed_checks \
                 where written_at <= $2 and coalesce(lease_expires_at, $1) <= $1 \
                 order by written_at limit 1 for update skip locked) \
             returning repository, changeset",
            )
            .bind(now)
            .bind(written_before)
            .bind(lease)
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?
            .map(|(repository, changeset)| {
                Ok(OwedCheck {
                    repository: conversion::repository(repository).map_err(backend)?,
                    changeset: conversion::address(changeset).map_err(backend)?,
                })
            })
            .transpose()
    }

    async fn delete(&self, owed: OwedCheck) -> Result<(), OwedChecksError> {
        let repository = conversion::repository_column(owed.repository).map_err(backend)?;
        self.statements
            .query("delete from owed_checks where repository = $1 and changeset = $2")
            .bind(repository)
            .bind(owed.changeset.digest().as_slice())
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }
}
