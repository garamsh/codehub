//! The one place a statement of this crate is made (ADR 0054).
//!
//! sqlx names every statement it sends as a persistent one and closes a named statement only when
//! it falls out of the connection's statement cache, so with the cache off a named statement is
//! never closed. A pooler that hands one server session to many clients then meets the same name
//! twice. A statement sent unnamed is parsed and dropped with its portal, which any such pooler
//! passes. [`Statements`] decides, from the cache size the pool was opened with, whether a
//! statement is persistent, and a test fails where `sqlx::query`, `sqlx::query_as` or
//! `sqlx::query_scalar` is called anywhere else in the crate's sources, so a new statement cannot
//! forget it.

use sqlx::postgres::{PgArguments, PgRow};
use sqlx::query::{Query, QueryAs, QueryScalar};
use sqlx::{FromRow, Postgres, SqlSafeStr};

/// A statement that returns no typed row, as [`Statements::query`] makes it, for a function that
/// binds its arguments.
pub(crate) type Statement<'q> = Query<'q, Postgres, PgArguments>;

/// Whether the statements of a pool are persistent: named, and kept in the connection's cache.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Statements {
    persistent: bool,
}

impl Statements {
    /// The statements of a pool whose connections keep `cache` prepared statements; none keeps
    /// every statement unnamed.
    pub(crate) const fn new(cache: usize) -> Self {
        Self {
            persistent: cache > 0,
        }
    }

    /// A statement that returns no typed row.
    pub(crate) fn query<'q>(self, sql: impl SqlSafeStr) -> Query<'q, Postgres, PgArguments> {
        sqlx::query(sql).persistent(self.persistent)
    }

    /// A statement whose rows are read as `O`.
    pub(crate) fn query_as<'q, O>(
        self,
        sql: impl SqlSafeStr,
    ) -> QueryAs<'q, Postgres, O, PgArguments>
    where
        O: for<'r> FromRow<'r, PgRow>,
    {
        sqlx::query_as(sql).persistent(self.persistent)
    }

    /// A statement whose one column is read as `O`.
    pub(crate) fn query_scalar<'q, O>(
        self,
        sql: impl SqlSafeStr,
    ) -> QueryScalar<'q, Postgres, O, PgArguments>
    where
        (O,): for<'r> FromRow<'r, PgRow>,
    {
        sqlx::query_scalar(sql).persistent(self.persistent)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;
    use std::time::Duration;

    use app::domain::checks::job_token::JobTokenHash;
    use app::domain::checks::pool::RunnerStatement;
    use app::domain::ledger::changeset::Changeset;
    use app::domain::organisation::repository::RepositoryId;
    use app::domain::store::address::Address;
    use app::domain::store::ancestry::Skip;
    use app::port::driven::checks::job_queue::JobQueue;
    use app::port::driven::index::derived_data::DerivedData;
    use app::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
    use app::port::driven::store::commits::{Commits, NewCommit};
    use test_support::TestDatabase;

    use crate::{
        Database, PostgresChangesetLog, PostgresCommits, PostgresDerivedData, PostgresJobQueue,
        PostgresOptions,
    };

    /// The prepared statements the one connection of a pool holds after the adapters ran, for a
    /// pool opened with `cache`.
    async fn prepared_after_the_adapters_ran(cache: usize) -> i64 {
        let created = TestDatabase::new().await;
        let url = created.url();
        // The migrations send named statements of their own, so a pool of its own applies them.
        let migrating = Database::connect(&url, 1).await.unwrap();
        migrating.migrate().await.unwrap();
        let database = Database::open(PostgresOptions {
            url: &url,
            pool_size: 1,
            acquire_timeout: Duration::from_secs(5),
            statement_timeout: Duration::ZERO,
            statement_cache: cache,
            read_url: None,
        })
        .await
        .unwrap();
        let log = PostgresChangesetLog::new(&database);
        let derived = PostgresDerivedData::new(&database);
        let commits = PostgresCommits::new(&database);
        let queue = PostgresJobQueue::new(&database);
        // No repository exists, so most of these are refused; each is still sent to the server.
        let repository = RepositoryId::new(1);
        let id = Address::of(b"changeset");
        let changeset = Changeset {
            parents: Vec::new(),
            author: "ada".to_owned(),
            timestamp: 1,
            message: "one".to_owned(),
            changes: BTreeMap::new(),
        };
        let _ = log.append(repository, changeset.clone()).await;
        let _ = log.get(repository, id).await;
        let _ = log.read_ref(repository, Ref::Main).await;
        let _ = log.compare_and_swap(repository, Ref::Main, None, id).await;
        let commit = NewCommit {
            encoding: changeset.encode().unwrap(),
            root: id,
            folders: BTreeMap::new(),
            skip: Skip::ROOT,
            adds: Vec::new(),
        };
        let _ = commits.write(repository, &commit).await;
        let _ = derived.root(repository, id).await;
        let token = JobTokenHash::new([0; 32]);
        let _ = queue
            .claim(&[], &RunnerStatement::default(), 0, 30, token)
            .await;
        let _ = queue.expire(0).await;
        assert!(database.is_writable().await.unwrap());
        assert!(database.schema_is_current().await.unwrap());

        sqlx::query_scalar("select count(*) from pg_prepared_statements")
            .persistent(false)
            .fetch_one(&database.pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn with_no_statement_cache_a_connection_prepares_no_statement() {
        assert_eq!(prepared_after_the_adapters_ran(0).await, 0);
    }

    #[tokio::test]
    async fn with_a_statement_cache_a_connection_keeps_its_prepared_statements() {
        assert!(prepared_after_the_adapters_ran(100).await >= 4);
    }

    /// The functions of `sqlx` that make a statement without asking [`Statements`].
    const BYPASSES: [&str; 4] = ["query", "query_as", "query_scalar", "raw_sql"];

    /// The line numbers of `text` that make a statement without `Statements`: a call through the
    /// path of `sqlx`, or a `use` item that imports one of [`BYPASSES`], after which a bare
    /// `query(` would escape a search for the path.
    fn bypasses(text: &str) -> Vec<usize> {
        let mut found = Vec::new();
        let mut item = String::new();
        let mut item_from = 0;
        for (number, line) in text.lines().enumerate() {
            if BYPASSES.iter().any(|name| {
                line.contains(&format!("sqlx::{name}("))
                    || line.contains(&format!("sqlx::{name}::"))
            }) {
                found.push(number + 1);
            }
            let trimmed = line.trim_start();
            if item.is_empty() && !(trimmed.starts_with("use ") || trimmed.starts_with("pub use "))
            {
                continue;
            }
            if item.is_empty() {
                item_from = number + 1;
            }
            item.push(' ');
            item.push_str(line.trim());
            if line.trim_end().ends_with(';') {
                if imports_a_bypass(&item) {
                    found.push(item_from);
                }
                item.clear();
            }
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    /// Whether `item`, a `use` item on one line, imports a function of
    /// [`BYPASSES`] from `sqlx` by name, in a group, renamed or by a glob.
    fn imports_a_bypass(item: &str) -> bool {
        let Some(path) = item.split_once("sqlx::").map(|(_, rest)| rest) else {
            return false;
        };
        let path = path.trim_end_matches(';').trim();
        let names = path
            .strip_prefix('{')
            .map_or(path, |group| group.trim_end_matches('}'));
        names.split(',').any(|name| {
            name.split_whitespace()
                .next()
                .is_some_and(|name| name == "*" || BYPASSES.contains(&name))
        })
    }

    #[test]
    fn no_statement_is_made_but_through_statements() {
        let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut strays = Vec::new();
        let mut directories = vec![sources];
        let mut files = Vec::new();
        while let Some(directory) = directories.pop() {
            for entry in fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    directories.push(path);
                } else {
                    files.push(path);
                }
            }
        }
        for path in files {
            if path.file_name().is_some_and(|name| name == "statements.rs") {
                continue;
            }
            let text = fs::read_to_string(&path).unwrap();
            for number in bypasses(&text) {
                strays.push(format!("{}:{number}", path.display()));
            }
        }
        assert!(
            strays.is_empty(),
            "statements made without Statements, which sets whether they are persistent: {strays:?}"
        );
    }

    #[test]
    fn the_guard_sees_a_call_by_its_path_and_an_import_in_every_form() {
        for source in [
            "let _ = sqlx::query(\"select 1\");",
            "let _ = sqlx::query_as::<_, (i64,)>(\"select 1\");",
            "let _ = sqlx::raw_sql(\"select 1\");",
            "use sqlx::query;",
            "use sqlx::query_scalar as scalar;",
            "use sqlx::{PgPool, query};",
            "use sqlx::{\n    PgPool,\n    query_as,\n};",
            "use sqlx::*;",
            "pub use sqlx::raw_sql;",
        ] {
            assert_eq!(bypasses(source).len(), 1, "{source}");
        }
        for source in [
            "use sqlx::PgPool;",
            "use sqlx::postgres::{PgConnectOptions, PgPoolOptions};",
            "let _ = self.statements.query(\"select 1\");",
        ] {
            assert!(bypasses(source).is_empty(), "{source}");
        }
    }
}
