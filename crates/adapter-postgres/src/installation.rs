use app::port::driven::tenancy::ownership::{Installation, OwnershipError};
use sqlx::PgPool;

use crate::database::Database;
use crate::statements::Statements;

/// The installation as PostgreSQL records it: the one row of `installation` (migration 0038), and
/// the sequence that numbers `repositories`.
pub struct PostgresInstallation {
    pool: PgPool,
    statements: Statements,
}

impl PostgresInstallation {
    /// The installation `database` records.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }
}

fn backend(error: impl std::fmt::Display) -> OwnershipError {
    OwnershipError(format!("the database failed: {error}"))
}

#[async_trait::async_trait]
impl Installation for PostgresInstallation {
    async fn id(&self) -> Result<String, OwnershipError> {
        self.statements
            .query_scalar::<String>("select id from installation")
            .fetch_one(&self.pool)
            .await
            .map_err(backend)
    }

    async fn highest_repository(&self) -> Result<u64, OwnershipError> {
        // The sequence, not the rows: a purged repository's id stays issued. A sequence never
        // drawn from has no last value.
        let highest = self
            .statements
            .query_scalar::<Option<i64>>(
                "select last_value from pg_sequences \
                 where format('%I.%I', schemaname, sequencename)::regclass \
                     = pg_get_serial_sequence('repositories', 'id')::regclass",
            )
            .fetch_one(&self.pool)
            .await
            .map_err(backend)?;
        u64::try_from(highest.unwrap_or(0)).map_err(backend)
    }
}
