//! When the pools ask a connection whether it is alive before they lend it out.

#[cfg(test)]
pub mod common;

use std::str::FromStr;
use std::time::Duration;

use adapter_postgres::{Database, PostgresChangesetLog, PostgresOptions};
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError};
use common::proxy::Proxy;
use sqlx::postgres::PgConnectOptions;
use test_support::TestDatabase;

/// The primary's pool, or the read replica's, of one connection through a proxy.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
enum Pool {
    Primary,
    Replica,
}

/// A pool whose connection goes through a proxy, and the log over it.
#[cfg(test)]
struct Setup {
    proxy: Proxy,
    log: PostgresChangesetLog,
    _database: TestDatabase,
}

#[cfg(test)]
impl Setup {
    async fn new(pool: Pool) -> Self {
        let test = TestDatabase::new().await;
        let url = test.url();
        let direct = Database::connect(&url, 1).await.unwrap();
        direct.migrate().await.unwrap();
        let options = PgConnectOptions::from_str(&url).unwrap();
        let upstream = format!("{}:{}", options.get_host(), options.get_port());
        let proxy = Proxy::start(upstream.clone()).await;
        let proxied = proxy.url(&url, &upstream);
        let (primary, replica) = match pool {
            Pool::Primary => (proxied.as_str(), None),
            Pool::Replica => (url.as_str(), Some(proxied.as_str())),
        };
        let database = Database::open(PostgresOptions {
            url: primary,
            pool_size: 1,
            acquire_timeout: Duration::from_secs(10),
            statement_timeout: Duration::ZERO,
            statement_cache: 100,
            read_url: replica,
        })
        .await
        .unwrap();
        Self {
            proxy,
            log: PostgresChangesetLog::new(&database),
            _database: test,
        }
    }

    /// The pings that `times` reads one after another make, each taking the connection and
    /// returning it, once there are at least `expected`: the ping of a return follows its read,
    /// in the background.
    async fn pings(&self, times: u64, expected: u64) -> u64 {
        let before = self.proxy.pings();
        for _ in 0..times {
            let address = Address::from_digest([1; 32]);
            assert_eq!(
                self.log.get(RepositoryId::new(1), address).await,
                Err(ChangesetLogError::NotFound(address))
            );
        }
        tokio::time::timeout(Duration::from_secs(30), async {
            while self.proxy.pings() - before < expected {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("fewer pings than expected");
        // One ping more than expected would show within this.
        tokio::time::sleep(Duration::from_millis(50)).await;
        self.proxy.pings() - before
    }
}

/// Each return asks the connection once, whichever pool it is of. Taking it asks again only
/// where it was idle for longer than a second.
#[tokio::test]
async fn a_connection_is_asked_before_use_only_where_it_was_idle_for_a_second() {
    for pool in [Pool::Primary, Pool::Replica] {
        let setup = Setup::new(pool).await;
        setup.pings(1, 1).await;

        let returns = 5;
        assert_eq!(setup.pings(returns, returns).await, returns, "{pool:?}");

        tokio::time::sleep(Duration::from_millis(1_200)).await;
        assert_eq!(setup.pings(1, 1 + 1).await, 1 + 1, "{pool:?}");
    }
}
