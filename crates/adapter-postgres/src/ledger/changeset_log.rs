use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use app::domain::ledger::changeset::Changeset;
use app::domain::ledger::proposal::ProposalName;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::ancestry::Skip;
use app::domain::store::path::Path;
use app::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError, Ref};
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::index::derived_data;
use crate::retry;
use crate::statements::Statements;

/// How many changesets of `main` a settled swap looks through for its own, where it has to walk.
const SETTLE_DEPTH: usize = 1000;
/// How long a settled swap waits for the backend that ran its statement to stop, the retries of
/// its looks included.
const STOP_BOUND: Duration = Duration::from_secs(5);
/// The pause between two looks at that backend.
const STOP_POLL: Duration = Duration::from_millis(10);

/// A tag that tells the statement of one swap attempt from every other statement of the database,
/// in whichever process and on whichever backend it runs.
fn swap_tag() -> String {
    static ATTEMPTS: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let attempt = ATTEMPTS.fetch_add(1, Ordering::Relaxed);
    format!("/*swap {}-{nanos}-{attempt}*/", std::process::id())
}

/// Seconds since 1970-01-01T00:00:00Z, when an owed-checks entry is written.
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        })
}

/// The changeset log and the refs in PostgreSQL.
///
/// A ref moves in one statement, so two moves of the same ref cannot interleave: the second finds
/// the row the first left and moves nothing. The statement carries a tag of its attempt, so its
/// text is new each time: with a statement cache it is prepared by name and the cache evicts it in
/// turn, and with none it is sent unnamed (ADR 0054). Where the connection fails after the
/// statement was sent, the backend that runs it may still commit it. The swap is settled in two
/// steps: the backend is stopped, found by the tag in `pg_stat_activity` and not by a pid kept per
/// connection, which a transaction pooler would make the wrong backend; then the swap is won
/// exactly where the new changeset is `main` or on its first-parent chain.
pub struct PostgresChangesetLog {
    pool: PgPool,
    statements: Statements,
    database: Database,
}

impl PostgresChangesetLog {
    /// A changeset log over `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
            database: database.clone(),
        }
    }

    /// The answer of a swap whose connection failed after the statement tagged `tag` was sent:
    /// the statement is stopped, and then `main` tells by identity whether it won.
    async fn settle(
        &self,
        repository: RepositoryId,
        name: &Ref,
        expected: Option<Address>,
        new: Address,
        tag: &str,
        error: &sqlx::Error,
    ) -> Result<(), ChangesetLogError> {
        self.stop_statement(tag).await.map_err(|_| backend(error))?;
        let current = self.read_ref(repository, name.clone()).await?;
        let won = match current {
            None => false,
            Some(current) if current == new => true,
            Some(current) => self
                .on_chain(repository, new, current)
                .await
                .map_err(|_| backend(error))?,
        };
        if won {
            Ok(())
        } else if current == expected {
            Err(backend(error))
        } else {
            Err(ChangesetLogError::RefMoved { current })
        }
    }

    /// Whether `ancestor` is on the first-parent chain of `head`, found by the skip lists in
    /// logarithmic reads. Where an entry is not recorded, as for a changeset appended before
    /// they were, the chain is walked instead, through at most [`SETTLE_DEPTH`] changesets.
    async fn on_chain(
        &self,
        repository: RepositoryId,
        ancestor: Address,
        head: Address,
    ) -> Result<bool, ChangesetLogError> {
        let column = repository_column(repository)?;
        if let Some(target) = self.skip(column, ancestor).await? {
            let mut at = head;
            while let Some(skip) = self.skip(column, at).await? {
                match skip.toward(target.depth) {
                    Some(next) => at = next,
                    None => return Ok(at == ancestor),
                }
            }
        }
        Ok(self
            .first_parent_chain(repository, Some(head), Some(ancestor), SETTLE_DEPTH)
            .await?
            .is_some())
    }

    /// `changeset`'s skip list entry, read from the primary.
    async fn skip(
        &self,
        repository: i64,
        changeset: Address,
    ) -> Result<Option<Skip>, ChangesetLogError> {
        retry::idempotent(|| {
            derived_data::skip_row(self.statements, &self.pool, repository, changeset)
        })
        .await
        .map_err(backend)?
        .map(|row| derived_data::skip_from_row(row).map_err(ChangesetLogError::Backend))
        .transpose()
    }

    /// Ends the backend that runs a statement tagged `tag`, if one does, and waits until none runs
    /// it: a backend that is idle ran its statement to its end, and one that was ended rolled an
    /// unfinished transaction back, so the statement cannot commit after this returns.
    async fn stop_statement(&self, tag: &str) -> Result<(), sqlx::Error> {
        // A failover that leaves no connection for a moment is ridden out by the retry of each
        // look, and the whole is bounded by STOP_BOUND, which no retry may outlast.
        tokio::time::timeout(STOP_BOUND, async {
            loop {
                let running = retry::idempotent(|| async {
                    self.statements
                        .query_scalar::<bool>(
                            "select pg_terminate_backend(pid) from pg_stat_activity \
                 where datname = current_database() and pid <> pg_backend_pid() \
                   and state <> 'idle' and position($1 in query) > 0",
                        )
                        .bind(tag)
                        .fetch_all(&self.pool)
                        .await
                })
                .await?;
                if running.is_empty() {
                    return Ok(());
                }
                tokio::time::sleep(STOP_POLL).await;
            }
        })
        .await
        .unwrap_or(Err(sqlx::Error::PoolTimedOut))
    }

    /// The answer of a chain that ended without `base`: `None` where the log holds `base`, and
    /// not found where it does not.
    async fn beyond(
        &self,
        repository: i64,
        base: Address,
    ) -> Result<Option<Vec<Changeset>>, ChangesetLogError> {
        let held = retry::idempotent(|| async move {
            self.statements
                .query_scalar::<bool>(
                    "select exists (select 1 from changesets where repository = $1 and id = $2)",
                )
                .bind(repository)
                .bind(base.digest().as_slice())
                .fetch_one(&self.pool)
                .await
        })
        .await
        .map_err(backend)?;
        if held {
            Ok(None)
        } else {
            Err(ChangesetLogError::NotFound(base))
        }
    }

    async fn current(
        &self,
        repository: i64,
        key: &Key,
    ) -> Result<Option<Address>, ChangesetLogError> {
        let statement = match key {
            Key::Named(_) => "select target from refs where repository = $1 and name = $2",
            Key::Folder(_) => {
                "select target from folder_refs where repository = $1 and folder = $2"
            }
        };
        retry::idempotent(|| async move {
            let query = self
                .statements
                .query_scalar::<Vec<u8>>(statement)
                .bind(repository);
            match key {
                Key::Named(name) => query.bind(name.as_str()),
                Key::Folder(folder) => query.bind(folder.as_slice()),
            }
            .fetch_optional(&self.pool)
            .await
        })
        .await
        .map_err(backend)?
        .map(|bytes| conversion::address(bytes).map_err(ChangesetLogError::Backend))
        .transpose()
    }
}

/// Whether a statement that failed with `error` may have committed: the connection broke after it
/// was sent, or the server ended the session (SQLSTATE 57P01, 57P02, 57P03 and the class 08).
pub(super) fn outcome_unknown(error: &sqlx::Error) -> bool {
    if let sqlx::Error::Database(error) = error {
        return error.code().is_some_and(|code| {
            matches!(&*code, "57P01" | "57P02" | "57P03") || code.starts_with("08")
        });
    }
    matches!(
        error,
        sqlx::Error::Io(_)
            | sqlx::Error::Tls(_)
            | sqlx::Error::Protocol(_)
            | sqlx::Error::WorkerCrashed
    )
}

fn backend(error: impl ToString) -> ChangesetLogError {
    ChangesetLogError::Backend(error.to_string())
}

fn repository_column(repository: RepositoryId) -> Result<i64, ChangesetLogError> {
    conversion::repository_column(repository).map_err(ChangesetLogError::Backend)
}

/// Where a ref is stored: a repository's own refs by name in `refs`, a proposal as
/// `proposal/<name>` among them, and a folder's `last-green` by the folder's bytes in
/// `folder_refs`, which need not be UTF-8.
enum Key {
    Named(String),
    Folder(Vec<u8>),
}

/// What a proposal's name in `refs` starts with.
const PROPOSAL: &str = "proposal/";

impl Key {
    fn of(name: &Ref) -> Self {
        match name {
            Ref::Main => Self::Named("main".to_owned()),
            Ref::LastGreen => Self::Named("last-green".to_owned()),
            Ref::FolderLastGreen(folder) => Self::Folder(conversion::path_column(folder)),
            Ref::Proposal(proposal) => Self::Named(format!("{PROPOSAL}{proposal}")),
        }
    }

    /// The table that holds the ref, and the column that tells it from the others there.
    const fn place(&self) -> (&'static str, &'static str) {
        match self {
            Self::Named(_) => ("refs", "name"),
            Self::Folder(_) => ("folder_refs", "folder"),
        }
    }
}

#[async_trait::async_trait]
impl ChangesetLog for PostgresChangesetLog {
    async fn append(
        &self,
        repository: RepositoryId,
        changeset: Changeset,
    ) -> Result<Address, ChangesetLogError> {
        let encoding = changeset.encode().map_err(ChangesetLogError::Encode)?;
        let id = Address::of(&encoding);
        let repository = repository_column(repository)?;
        let encoding = &encoding;
        retry::idempotent(|| async move {
            self.statements
                .query(
                    "insert into changesets (repository, id, encoding) values ($1, $2, $3) \
                 on conflict (repository, id) do nothing",
                )
                .bind(repository)
                .bind(id.digest().as_slice())
                .bind(encoding.clone())
                .execute(&self.pool)
                .await
        })
        .await
        .map_err(backend)?;
        Ok(id)
    }

    async fn get(
        &self,
        repository: RepositoryId,
        id: Address,
    ) -> Result<Changeset, ChangesetLogError> {
        let repository = repository_column(repository)?;
        let encoding = self
            .database
            .immutable(|pool| async move {
                self.statements
                    .query_scalar::<Vec<u8>>(
                        "select encoding from changesets where repository = $1 and id = $2",
                    )
                    .bind(repository)
                    .bind(id.digest().as_slice())
                    .fetch_optional(&pool)
                    .await
            })
            .await
            .map_err(backend)?
            .ok_or(ChangesetLogError::NotFound(id))?;
        Changeset::decode(&encoding).map_err(backend)
    }

    async fn first_parent_chain(
        &self,
        repository: RepositoryId,
        head: Option<Address>,
        base: Option<Address>,
        limit: usize,
    ) -> Result<Option<Vec<Changeset>>, ChangesetLogError> {
        let column = repository_column(repository)?;
        let Some(head) = head else {
            return match base {
                None => Ok(Some(Vec::new())),
                Some(base) => self.beyond(column, base).await,
            };
        };
        if base == Some(head) {
            return Ok(Some(Vec::new()));
        }
        let base_digest = base.as_ref().map(|base| base.digest().as_slice());
        // The first parent sits at a fixed offset of the encoding, whose format version 1 is that
        // of ADR 0016: a version byte, a kind byte, a four-byte parent count, then the first
        // parent as an algorithm byte, a four-byte length and its 32-byte digest. Another version
        // ends the walk at its changeset, which then fails to decode.
        let rows = retry::idempotent(|| async move {
            self.statements
                .query_as::<(Vec<u8>, Vec<u8>)>(
                    "with recursive chain (depth, id, encoding) as ( \
                 select 0, id, encoding from changesets where repository = $1 and id = $2 \
                 union all \
                 select chain.depth + 1, parent.id, parent.encoding \
                 from chain join changesets parent \
                   on parent.repository = $1 \
                  and parent.id = substring(chain.encoding from 12 for 32) \
                 where get_byte(chain.encoding, 0) = 1 \
                   and substring(chain.encoding from 3 for 4) <> '\\x00000000'::bytea \
                   and chain.id is distinct from $3 \
                   and chain.depth < $4 \
             ) select id, encoding from chain order by depth",
                )
                .bind(column)
                .bind(head.digest().as_slice())
                .bind(base_digest)
                .bind(i64::try_from(limit).unwrap_or(i64::MAX))
                .fetch_all(&self.pool)
                .await
        })
        .await
        .map_err(backend)?;
        let mut chain = Vec::with_capacity(rows.len());
        for (id, encoding) in rows {
            if base_digest == Some(id.as_slice()) {
                return Ok(Some(chain));
            }
            chain.push(Changeset::decode(&encoding).map_err(backend)?);
        }
        if chain.len() > limit {
            return Err(ChangesetLogError::Backend(format!(
                "the first-parent chain is longer than {limit}"
            )));
        }
        let Some(last) = chain.last() else {
            return Err(ChangesetLogError::NotFound(head));
        };
        match (last.parents.first(), base) {
            (Some(parent), _) => Err(ChangesetLogError::NotFound(*parent)),
            (None, None) => Ok(Some(chain)),
            (None, Some(base)) => self.beyond(column, base).await,
        }
    }

    async fn first_parents(
        &self,
        repository: RepositoryId,
        head: Address,
        limit: usize,
    ) -> Result<Vec<(Address, Changeset)>, ChangesetLogError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let column = repository_column(repository)?;
        let rows = i64::try_from(limit).unwrap_or(i64::MAX);
        // The first parent's offset in the encoding is the one `first_parent_chain` reads.
        let encodings = retry::idempotent(|| async move {
            self.statements
                .query_scalar::<Vec<u8>>(
                    "with recursive chain (depth, encoding) as ( \
                     select 0, encoding from changesets where repository = $1 and id = $2 \
                     union all \
                     select chain.depth + 1, parent.encoding \
                     from chain join changesets parent \
                       on parent.repository = $1 \
                      and parent.id = substring(chain.encoding from 12 for 32) \
                     where get_byte(chain.encoding, 0) = 1 \
                       and substring(chain.encoding from 3 for 4) <> '\\x00000000'::bytea \
                       and chain.depth + 1 < $3 \
                 ) select encoding from chain order by depth",
                )
                .bind(column)
                .bind(head.digest().as_slice())
                .bind(rows)
                .fetch_all(&self.pool)
                .await
        })
        .await
        .map_err(backend)?;
        let mut chain = Vec::with_capacity(encodings.len());
        for encoding in encodings {
            let id = Address::of(&encoding);
            chain.push((id, Changeset::decode(&encoding).map_err(backend)?));
        }
        // A chain shorter than asked ends at a first changeset, or at one the log lacks.
        let Some((_, last)) = chain.last() else {
            return Err(ChangesetLogError::NotFound(head));
        };
        match last.parents.first() {
            Some(parent) if chain.len() < limit => Err(ChangesetLogError::NotFound(*parent)),
            _ => Ok(chain),
        }
    }

    async fn read_ref(
        &self,
        repository: RepositoryId,
        name: Ref,
    ) -> Result<Option<Address>, ChangesetLogError> {
        self.current(repository_column(repository)?, &Key::of(&name))
            .await
    }

    async fn compare_and_swap(
        &self,
        repository: RepositoryId,
        name: Ref,
        expected: Option<Address>,
        new: Address,
    ) -> Result<(), ChangesetLogError> {
        let column = repository_column(repository)?;
        let tag = swap_tag();
        let key = Key::of(&name);
        let (table, by) = key.place();
        let write = match expected {
            None => format!(
                "insert into {table} (repository, {by}, target) values ($1, $2, $3) \
                 on conflict (repository, {by}) do nothing"
            ),
            Some(_) => format!(
                "update {table} set target = $3 \
                 where repository = $1 and {by} = $2 and target = $4"
            ),
        };
        // A swap of `main` writes its owed-checks entry in the same statement, so the two commit
        // or neither does. The statement affects as many rows as its insert writes: one where the
        // ref moved, and none where it did not. An entry already there, of a changeset that was
        // `main` before, is written anew and so still counts the move.
        let statement = match name {
            Ref::Main => {
                let written_at = if expected.is_none() { "$4" } else { "$5" };
                format!(
                    "{tag} with moved as ({write} returning repository) \
                     insert into owed_checks (repository, changeset, written_at) \
                     select repository, $3, {written_at} from moved \
                     on conflict (repository, changeset) do update \
                     set written_at = excluded.written_at, lease_expires_at = null"
                )
            }
            Ref::LastGreen | Ref::FolderLastGreen(_) | Ref::Proposal(_) => {
                format!("{tag} {write}")
            }
        };
        // The tag is digits and dashes made here, the table and column are constants, and nothing
        // in the text is what a caller supplies. The text is new
        // for every attempt, so with a statement cache it is named once and the cache evicts it in
        // turn; sent unnamed behind a transaction pooler it would fail, its two rounds going to
        // two backends (ADR 0054).
        let query = self
            .statements
            .query(sqlx::AssertSqlSafe(statement))
            .bind(column);
        let query = match &key {
            Key::Named(name) => query.bind(name.as_str()),
            Key::Folder(folder) => query.bind(folder.as_slice()),
        }
        .bind(new.digest().as_slice());
        let query = match expected {
            None => query,
            Some(expected) => query.bind(expected.digest().as_slice()),
        };
        let query = match name {
            Ref::Main => query.bind(now()),
            Ref::LastGreen | Ref::FolderLastGreen(_) | Ref::Proposal(_) => query,
        };
        let moved = match query.execute(&self.pool).await {
            Ok(done) => done.rows_affected(),
            Err(error) if outcome_unknown(&error) => {
                return self
                    .settle(repository, &name, expected, new, &tag, &error)
                    .await;
            }
            Err(error) => return Err(backend(error)),
        };
        if moved == 1 {
            return Ok(());
        }
        Err(ChangesetLogError::RefMoved {
            current: self.current(column, &key).await?,
        })
    }

    async fn delete_ref(
        &self,
        repository: RepositoryId,
        name: Ref,
        expected: Address,
    ) -> Result<(), ChangesetLogError> {
        let column = repository_column(repository)?;
        let key = Key::of(&name);
        let statement = match key {
            Key::Named(_) => "delete from refs where repository = $1 and name = $2 and target = $3",
            Key::Folder(_) => {
                "delete from folder_refs where repository = $1 and folder = $2 and target = $3"
            }
        };
        let query = self.statements.query(statement).bind(column);
        // Not retried: the delete removes only a ref still at `expected`, so one whose outcome is
        // unknown is safe to report as failed and to ask again.
        let removed = match &key {
            Key::Named(name) => query.bind(name.as_str()),
            Key::Folder(folder) => query.bind(folder.as_slice()),
        }
        .bind(expected.digest().as_slice())
        .execute(&self.pool)
        .await
        .map_err(backend)?
        .rows_affected();
        if removed == 1 {
            return Ok(());
        }
        Err(ChangesetLogError::RefMoved {
            current: self.current(column, &key).await?,
        })
    }

    async fn folder_refs(
        &self,
        repository: RepositoryId,
    ) -> Result<BTreeMap<Path, Address>, ChangesetLogError> {
        let column = repository_column(repository)?;
        retry::idempotent(|| async move {
            self.statements
                .query_as::<(Vec<u8>, Vec<u8>)>(
                    "select folder, target from folder_refs where repository = $1",
                )
                .bind(column)
                .fetch_all(&self.pool)
                .await
        })
        .await
        .map_err(backend)?
        .into_iter()
        .map(|(folder, target)| {
            let folder = conversion::path(&folder).map_err(ChangesetLogError::Backend)?;
            let target = conversion::address(target).map_err(ChangesetLogError::Backend)?;
            Ok((folder, target))
        })
        .collect()
    }

    async fn proposal_refs(
        &self,
        repository: RepositoryId,
    ) -> Result<BTreeMap<ProposalName, Address>, ChangesetLogError> {
        let column = repository_column(repository)?;
        retry::idempotent(|| async move {
            self.statements
                .query_as::<(String, Vec<u8>)>(
                    "select name, target from refs \
                     where repository = $1 and starts_with(name, $2)",
                )
                .bind(column)
                .bind(PROPOSAL)
                .fetch_all(&self.pool)
                .await
        })
        .await
        .map_err(backend)?
        .into_iter()
        .map(|(name, target)| {
            let proposal = name
                .strip_prefix(PROPOSAL)
                .and_then(|proposal| proposal.parse().ok())
                .ok_or_else(|| {
                    ChangesetLogError::Backend(format!("{name} is not a proposal ref's name"))
                })?;
            let target = conversion::address(target).map_err(ChangesetLogError::Backend)?;
            Ok((proposal, target))
        })
        .collect()
    }

    async fn changesets(
        &self,
        repository: RepositoryId,
        after: Option<Address>,
        limit: usize,
    ) -> Result<Vec<(Address, Changeset)>, ChangesetLogError> {
        let column = repository_column(repository)?;
        let after = after.map(|after| after.digest().to_vec());
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        // From the primary: a changeset appended a moment ago is one a sweep must read.
        retry::idempotent(|| {
            let after = after.clone();
            async move {
                self.statements
                    .query_as::<(Vec<u8>, Vec<u8>)>(
                        "select id, encoding from changesets \
                         where repository = $1 and ($2::bytea is null or id > $2) \
                         order by id limit $3",
                    )
                    .bind(column)
                    .bind(after)
                    .bind(limit)
                    .fetch_all(&self.pool)
                    .await
            }
        })
        .await
        .map_err(backend)?
        .into_iter()
        .map(|(id, encoding)| {
            let id = conversion::address(id).map_err(ChangesetLogError::Backend)?;
            Ok((id, Changeset::decode(&encoding).map_err(backend)?))
        })
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::error::Error;
    use std::fmt;

    use sqlx::error::{DatabaseError, ErrorKind};

    use super::outcome_unknown;

    #[derive(Debug)]
    struct Server(&'static str);

    impl fmt::Display for Server {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(formatter, "server error {}", self.0)
        }
    }

    impl Error for Server {}

    impl DatabaseError for Server {
        fn message(&self) -> &str {
            "server error"
        }

        fn code(&self) -> Option<Cow<'_, str>> {
            Some(Cow::Borrowed(self.0))
        }

        fn as_error(&self) -> &(dyn Error + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn Error + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn Error + Send + Sync + 'static> {
            self
        }

        fn kind(&self) -> ErrorKind {
            ErrorKind::Other
        }
    }

    fn server(code: &'static str) -> sqlx::Error {
        sqlx::Error::Database(Box::new(Server(code)))
    }

    #[test]
    fn a_broken_connection_or_a_session_the_server_ended_leaves_the_outcome_unknown() {
        let io = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        assert!(outcome_unknown(&sqlx::Error::Io(io)));
        assert!(outcome_unknown(&sqlx::Error::Protocol("bad".to_owned())));
        assert!(outcome_unknown(&sqlx::Error::WorkerCrashed));
        for code in ["57P01", "57P02", "57P03", "08000", "08006", "08P01"] {
            assert!(outcome_unknown(&server(code)), "{code}");
        }
    }

    #[test]
    fn an_error_the_server_answered_a_statement_with_leaves_no_doubt() {
        for code in ["23505", "40001", "40P01", "57014", "42601", "53300"] {
            assert!(!outcome_unknown(&server(code)), "{code}");
        }
        assert!(!outcome_unknown(&sqlx::Error::PoolTimedOut));
        assert!(!outcome_unknown(&sqlx::Error::RowNotFound));
    }
}
