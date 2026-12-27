use std::sync::Arc;

use app::domain::organisation::repository::RepositoryId;
use app::port::driven::store::commits::{Commits, CommitsError, HOLD, NewCommit};

use crate::conversion;
use crate::database::Database;
use crate::retry;

/// Writes a commit in one statement, which is one transaction and one round trip. The marks of
/// what it adds are locked first, in the order of their addresses as every other locker takes
/// them; the lock waits on a claim of the same row and reads the row as that left it. Where one is
/// claimed, no other part writes anything.
const WRITE: &str = "\
    with marked as materialized ( \
        select address, claimed from collection_marks \
        where repository = $1 and address = any($2::bytea[]) \
        order by address for update \
    ), refused as materialized ( \
        select address from marked where claimed order by address limit 1 \
    ), kept as ( \
        delete from collection_marks using marked \
        where collection_marks.repository = $1 and collection_marks.address = marked.address \
          and not collection_marks.claimed and not exists (select from refused) \
    ), folders as ( \
        insert into trees (repository, address, encoding) \
        select $1, address, encoding from unnest($3::bytea[], $4::bytea[]) as t (address, encoding) \
        where not exists (select from refused) \
        on conflict (repository, address) do nothing \
    ), root as ( \
        insert into tree_roots (repository, changeset, root) \
        select $1, $5::bytea, $6::bytea where not exists (select from refused) \
        on conflict (repository, changeset) do nothing \
    ), entry as ( \
        insert into changeset_skips (repository, changeset, depth, parent, jump, jump_depth) \
        select $1, $5::bytea, $8::bigint, $9::bytea, $10::bytea, $11::bigint \
        where not exists (select from refused) \
        on conflict (repository, changeset) do nothing \
    ), written as ( \
        insert into changesets (repository, id, encoding) \
        select $1, $5::bytea, $7::bytea where not exists (select from refused) \
        on conflict (repository, id) do nothing \
    ) \
    select (select address from refused), \
           floor(extract(epoch from clock_timestamp()))::bigint + $12::bigint";

/// The commits in PostgreSQL, in the tables the changeset log and derived data read.
pub struct PostgresCommits {
    database: Database,
}

impl PostgresCommits {
    /// The commits of the repositories in `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            database: database.clone(),
        }
    }
}

fn backend(error: impl ToString) -> CommitsError {
    CommitsError::Backend(error.to_string())
}

#[async_trait::async_trait]
impl Commits for PostgresCommits {
    async fn write(
        &self,
        repository: RepositoryId,
        commit: &NewCommit,
    ) -> Result<i64, CommitsError> {
        let column = conversion::repository_column(repository).map_err(backend)?;
        let id = commit.id();
        let mut addresses = Vec::with_capacity(commit.folders.len());
        let mut encodings = Vec::with_capacity(commit.folders.len());
        for (address, folder) in &commit.folders {
            addresses.push(*address);
            encodings.push(folder.encode().map_err(backend)?);
        }
        let digests: Vec<&[u8]> = addresses
            .iter()
            .map(|address| address.digest().as_slice())
            .collect();
        let adds: Vec<&[u8]> = commit
            .adds
            .iter()
            .map(|address| address.digest().as_slice())
            .collect();
        let skip = &commit.skip;
        let depth = i64::try_from(skip.depth).map_err(backend)?;
        let jump_depth = skip
            .jump
            .map(|jump| i64::try_from(jump.depth).map_err(backend))
            .transpose()?;
        let (adds, digests, encodings) = (&adds, &digests, &encodings);
        let cache = self.database.cache();
        let era = cache.era();
        // Each part writes what is a function of the commit, so a write whose outcome is unknown
        // is sent again.
        let (refused, until) = retry::idempotent(|| async move {
            self.database
                .statements
                .query_as::<(Option<Vec<u8>>, i64)>(WRITE)
                .bind(column)
                .bind(adds)
                .bind(digests)
                .bind(encodings)
                .bind(id.digest().as_slice())
                .bind(commit.root.digest().as_slice())
                .bind(commit.encoding.as_slice())
                .bind(depth)
                .bind(
                    skip.parent
                        .as_ref()
                        .map(|parent| parent.digest().as_slice()),
                )
                .bind(
                    skip.jump
                        .as_ref()
                        .map(|jump| jump.changeset.digest().as_slice()),
                )
                .bind(jump_depth)
                .bind(HOLD)
                .fetch_one(&self.database.pool)
                .await
        })
        .await
        .map_err(backend)?;
        if let Some(address) = refused {
            return Err(CommitsError::Missing(
                conversion::address(address).map_err(backend)?,
            ));
        }
        for (address, encoding) in addresses.into_iter().zip(encodings) {
            cache.put_folder(era, repository, address, Arc::from(encoding.as_slice()));
        }
        cache.put_root(era, repository, id, commit.root);
        cache.put_skip(era, repository, id, commit.skip);
        Ok(until)
    }
}
