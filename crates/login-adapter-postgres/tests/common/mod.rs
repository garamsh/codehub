//! A PostgreSQL database created for one test, and values the tests share.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use login_adapter_postgres::{LoginDatabase, LoginDatabaseOptions};
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection};

/// Tells apart the databases one test process creates within one nanosecond.
static CREATED: AtomicU32 = AtomicU32::new(0);

/// A database created for one test and dropped with it, on the server
/// `CODEHUB_TEST_POSTGRES_URL` names.
pub struct TestDatabase {
    server: String,
    name: String,
}

impl TestDatabase {
    /// Creates an empty database.
    ///
    /// # Panics
    ///
    /// Where the variable is not set or the database cannot be created.
    #[cfg(test)]
    pub async fn new() -> Self {
        let server = std::env::var("CODEHUB_TEST_POSTGRES_URL").unwrap();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!(
            "login_test_{}_{nanos}_{}",
            std::process::id(),
            CREATED.fetch_add(1, Ordering::Relaxed)
        );
        let mut admin = PgConnection::connect(&server).await.unwrap();
        admin
            .execute(AssertSqlSafe(format!("create database {name}")))
            .await
            .unwrap();
        Self { server, name }
    }

    /// The URL of the database: the server's with the database replaced.
    ///
    /// # Panics
    ///
    /// Where the server's URL names no database.
    #[cfg(test)]
    pub fn url(&self) -> String {
        let (base, _) = self.server.rsplit_once('/').unwrap();
        format!("{base}/{}", self.name)
    }

    /// A pool of two connections to the database.
    ///
    /// # Panics
    ///
    /// Where no connection is made.
    #[cfg(test)]
    pub async fn connect(&self) -> LoginDatabase {
        LoginDatabase::connect(LoginDatabaseOptions {
            url: &self.url(),
            pool_size: 2,
            acquire_timeout: Duration::from_secs(10),
            statement_timeout: Duration::from_secs(10),
        })
        .await
        .unwrap()
    }

    /// Runs `statement` on the database.
    ///
    /// # Panics
    ///
    /// Where it fails.
    #[cfg(test)]
    pub async fn run(&self, statement: &str) {
        let mut connection = PgConnection::connect(&self.url()).await.unwrap();
        connection
            .execute(AssertSqlSafe(statement.to_owned()))
            .await
            .unwrap();
    }
}

impl Drop for TestDatabase {
    fn drop(&mut self) {
        let (server, name) = (self.server.clone(), self.name.clone());
        // A thread of its own, since the test's runtime may be shutting down.
        let dropped = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            if let Ok(runtime) = runtime {
                runtime.block_on(async {
                    if let Ok(mut admin) = PgConnection::connect(&server).await {
                        let _ = admin
                            .execute(AssertSqlSafe(format!(
                                "drop database if exists {name} with (force)"
                            )))
                            .await;
                    }
                });
            }
        });
        let _ = dropped.join();
    }
}
