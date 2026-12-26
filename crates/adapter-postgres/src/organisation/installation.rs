use app::port::driven::organisation::ownership::{
    Installation, InstallationCheck, OwnershipError, Recorded, Stamp,
};
use sqlx::{PgPool, Postgres, Transaction};

use crate::database::Database;
use crate::statements::Statements;

/// The lock a check of the installation holds while it runs, which no other lock takes.
const CHECK_LOCK: i64 = 0x0468_0001;

/// The installation as PostgreSQL records it: the one row of `installation` (migrations 0038 and
/// 0044), and the sequence that numbers `repositories`.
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
    /// Holds a transaction open for the lock, so a check takes two of the pool's connections while
    /// it writes.
    async fn begin(&self) -> Result<Box<dyn InstallationCheck>, OwnershipError> {
        let mut lock = self.pool.begin().await.map_err(backend)?;
        self.statements
            .query("select pg_advisory_xact_lock($1)")
            .bind(CHECK_LOCK)
            .execute(&mut *lock)
            .await
            .map_err(backend)?;
        Ok(Box::new(PostgresCheck {
            _lock: lock,
            pool: self.pool.clone(),
            statements: self.statements,
        }))
    }
}

/// One check of a [`PostgresInstallation`]: the transaction holding the lock, which is rolled
/// back as it is dropped, and the pool every write is made and kept on.
struct PostgresCheck {
    _lock: Transaction<'static, Postgres>,
    pool: PgPool,
    statements: Statements,
}

#[derive(sqlx::FromRow)]
struct Row {
    id: String,
    last_value: Option<i64>,
    has_repositories: bool,
    stamp: Option<String>,
    next_stamp: Option<String>,
}

fn stamp(text: Option<String>) -> Result<Option<Stamp>, OwnershipError> {
    text.map(|text| text.parse::<Stamp>().map_err(backend))
        .transpose()
}

#[async_trait::async_trait]
impl InstallationCheck for PostgresCheck {
    async fn recorded(&mut self) -> Result<Recorded, OwnershipError> {
        // The sequence, not the rows: a purged repository's id stays issued. A sequence never
        // drawn from has no last value; nor does one the role may not read.
        let row = self
            .statements
            .query_as::<Row>(
                "select installation.id, sequences.last_value, \
                     exists (select from repositories) as has_repositories, \
                     installation.stamp, installation.next_stamp \
                 from installation \
                 left join pg_sequences sequences \
                     on format('%I.%I', sequences.schemaname, sequences.sequencename)::regclass \
                         = pg_get_serial_sequence('repositories', 'id')::regclass",
            )
            .fetch_one(&self.pool)
            .await
            .map_err(backend)?;
        let highest = match (row.last_value, row.has_repositories) {
            (Some(highest), _) => u64::try_from(highest).map_err(backend)?,
            (None, false) => 0,
            (None, true) => {
                return Err(OwnershipError(
                    "the database holds repositories, but the sequence that numbers them has no \
                     value this role may read"
                        .to_owned(),
                ));
            }
        };
        Ok(Recorded {
            id: row.id,
            highest_repository: highest,
            stamp: stamp(row.stamp)?,
            next: stamp(row.next_stamp)?,
        })
    }

    async fn propose(&mut self, read: Option<Stamp>, next: Stamp) -> Result<bool, OwnershipError> {
        let written = self
            .statements
            .query(
                "update installation set next_stamp = $2 where next_stamp is not distinct from $1",
            )
            .bind(read.map(|read| read.to_string()))
            .bind(next.to_string())
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(written.rows_affected() > 0)
    }

    async fn settle(&mut self, stamp: Stamp) -> Result<(), OwnershipError> {
        self.statements
            .query("update installation set stamp = $1 where next_stamp = $1")
            .bind(stamp.to_string())
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn skip_repositories(&mut self, highest: u64) -> Result<(), OwnershipError> {
        let highest = i64::try_from(highest).map_err(backend)?;
        self.statements
            .query(
                "select setval(sequence, $1) \
                 from (select pg_get_serial_sequence('repositories', 'id')::regclass as sequence) \
                     as numbering \
                 where $1 > coalesce(pg_sequence_last_value(sequence), 0)",
            )
            .bind(highest)
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }
}
