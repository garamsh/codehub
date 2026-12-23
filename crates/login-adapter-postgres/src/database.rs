//! The pool of connections to the database holding schema `login`, and its migrations.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use sqlx::PgPool;
use sqlx::migrate::Migrator;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

/// The schema the login module's tables and migration history are in.
pub const SCHEMA: &str = "login";

/// What a [`LoginDatabase`] is opened with.
#[derive(Clone, Copy, Debug)]
pub struct LoginDatabaseOptions<'a> {
    /// The URL of the database, which may name a user that has privileges on schema `login` alone.
    pub url: &'a str,
    /// The most connections to it.
    pub pool_size: u32,
    /// How long taking a connection from the pool waits before failing.
    pub acquire_timeout: Duration,
    /// How long one statement may run; zero sets no limit.
    pub statement_timeout: Duration,
}

/// A pool of connections to the database holding schema `login`, which the login module's
/// adapters share. Statements are sent unnamed, so that a transaction-mode pooler in front of the
/// database needs nothing of its own for them (ADR 0054).
#[derive(Clone, Debug)]
pub struct LoginDatabase {
    pub(crate) pool: PgPool,
}

/// Why the database could not be reached or migrated.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum LoginDatabaseError {
    /// Connecting or asking failed; carries a description.
    Connect(String),
    /// Applying the migrations failed; carries a description.
    Migrate(String),
}

impl fmt::Display for LoginDatabaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect(description) => {
                write!(f, "connecting to the login database failed: {description}")
            }
            Self::Migrate(description) => {
                write!(f, "migrating schema login failed: {description}")
            }
        }
    }
}

impl std::error::Error for LoginDatabaseError {}

/// The migrations of schema `login`, recorded in `login._sqlx_migrations` apart from the core's
/// history, the schema created before the first of them runs.
fn migrator() -> Migrator {
    let mut migrator = sqlx::migrate!("./migrations");
    migrator.create_schema(SCHEMA);
    migrator.dangerous_set_table_name("login._sqlx_migrations");
    migrator
}

impl LoginDatabase {
    /// Opens the pool `options` describe and checks that one connection is made.
    ///
    /// # Errors
    ///
    /// [`LoginDatabaseError::Connect`] where the URL is not a PostgreSQL URL or no connection is
    /// made.
    pub async fn connect(options: LoginDatabaseOptions<'_>) -> Result<Self, LoginDatabaseError> {
        let unreachable = |error: sqlx::Error| LoginDatabaseError::Connect(error.to_string());
        let connection = PgConnectOptions::from_str(options.url)
            .map_err(unreachable)?
            .statement_cache_capacity(0);
        let connection = if options.statement_timeout.is_zero() {
            connection
        } else {
            connection.options([(
                "statement_timeout",
                options.statement_timeout.as_millis().to_string(),
            )])
        };
        let pool = PgPoolOptions::new()
            .max_connections(options.pool_size)
            .acquire_timeout(options.acquire_timeout)
            .connect_with(connection)
            .await
            .map_err(unreachable)?;
        Ok(Self { pool })
    }

    /// Creates schema `login` where it is missing and applies the migrations it has not had, in
    /// order. The core's migrations and their history are not touched.
    ///
    /// # Errors
    ///
    /// [`LoginDatabaseError::Migrate`] where a migration fails or an applied one has changed.
    pub async fn migrate(&self) -> Result<(), LoginDatabaseError> {
        migrator()
            .run(&self.pool)
            .await
            .map_err(|error| LoginDatabaseError::Migrate(error.to_string()))
    }

    /// Whether schema `login` has applied every migration this build embeds. One that has applied
    /// migrations this build does not know is current too, as the core's schema is (ADR 0052).
    ///
    /// # Errors
    ///
    /// [`LoginDatabaseError::Connect`] where the database does not answer.
    pub async fn schema_is_current(&self) -> Result<bool, LoginDatabaseError> {
        let unanswered = |error: sqlx::Error| LoginDatabaseError::Connect(error.to_string());
        let recorded: bool =
            sqlx::query_scalar("select to_regclass('login._sqlx_migrations') is not null")
                .fetch_one(&self.pool)
                .await
                .map_err(unanswered)?;
        if !recorded {
            return Ok(false);
        }
        let applied: Option<i64> =
            sqlx::query_scalar("select max(version) from login._sqlx_migrations where success")
                .fetch_one(&self.pool)
                .await
                .map_err(unanswered)?;
        let latest = migrator().iter().map(|migration| migration.version).max();
        Ok(applied >= latest)
    }
}
