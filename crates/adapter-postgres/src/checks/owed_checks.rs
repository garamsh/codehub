use std::collections::BTreeSet;

use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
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
    async fn of(&self, repository: RepositoryId) -> Result<BTreeSet<Address>, OwedChecksError> {
        self.statements
            .query_as::<(Vec<u8>,)>("select changeset from owed_checks where repository = $1")
            .bind(conversion::repository_column(repository).map_err(backend)?)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?
            .into_iter()
            .map(|(changeset,)| conversion::address(changeset).map_err(backend))
            .collect()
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
