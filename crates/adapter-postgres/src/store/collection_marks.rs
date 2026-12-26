use std::collections::BTreeSet;

use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::port::driven::store::collection_marks::{CollectionMarks, CollectionMarksError, Mark};
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The collection marks in PostgreSQL: a row of `collection_marks` for each marked object
/// (migration 0039). A claim and a reference's check meet on the row's lock, and each reads the
/// row as the other left it.
pub struct PostgresCollectionMarks {
    pool: PgPool,
    statements: Statements,
}

impl PostgresCollectionMarks {
    /// The marks of the repositories in `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }
}

fn backend(error: impl ToString) -> CollectionMarksError {
    CollectionMarksError(error.to_string())
}

fn repository(repository: RepositoryId) -> Result<i64, CollectionMarksError> {
    conversion::repository_column(repository).map_err(backend)
}

fn digests(addresses: &[Address]) -> Vec<Vec<u8>> {
    addresses
        .iter()
        .map(|address| address.digest().to_vec())
        .collect()
}

fn addresses(rows: Vec<Vec<u8>>) -> Result<Vec<Address>, CollectionMarksError> {
    rows.into_iter()
        .map(|digest| conversion::address(digest).map_err(backend))
        .collect()
}

#[async_trait::async_trait]
impl CollectionMarks for PostgresCollectionMarks {
    async fn mark(
        &self,
        repository_id: RepositoryId,
        addresses: &[Address],
        now: i64,
    ) -> Result<(), CollectionMarksError> {
        self.statements
            .query(
                "insert into collection_marks (repository, address, marked_at) \
                 select $1, address, $3 from unnest($2::bytea[]) address \
                 on conflict (repository, address) do nothing",
            )
            .bind(repository(repository_id)?)
            .bind(digests(addresses))
            .bind(now)
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn marks(&self, repository_id: RepositoryId) -> Result<Vec<Mark>, CollectionMarksError> {
        let rows = self
            .statements
            .query_as::<(Vec<u8>, i64, bool)>(
                "select address, marked_at, claimed from collection_marks \
                 where repository = $1 order by address",
            )
            .bind(repository(repository_id)?)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        rows.into_iter()
            .map(|(address, marked_at, claimed)| {
                Ok(Mark {
                    address: conversion::address(address).map_err(backend)?,
                    marked_at,
                    claimed,
                })
            })
            .collect()
    }

    async fn claim(
        &self,
        repository_id: RepositoryId,
        addresses: &[Address],
    ) -> Result<Vec<Address>, CollectionMarksError> {
        // A row a reference removed first is not there to claim; one it waits on is claimed
        // first, and the reference then finds it claimed. The rows are locked in the order of
        // their addresses, as `keep` locks them, so that the two never wait on each other.
        let id = repository(repository_id)?;
        let digests = digests(addresses);
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        lock(self.statements, &mut transaction, id, &digests).await?;
        let rows = self
            .statements
            .query_scalar::<Vec<u8>>(
                "update collection_marks set claimed = true \
                 where repository = $1 and address = any($2) and not claimed \
                 returning address",
            )
            .bind(id)
            .bind(&digests)
            .fetch_all(&mut *transaction)
            .await
            .map_err(backend)?;
        transaction.commit().await.map_err(backend)?;
        let mut claimed = self::addresses(rows)?;
        claimed.sort();
        Ok(claimed)
    }

    async fn unmark(
        &self,
        repository_id: RepositoryId,
        addresses: &[Address],
    ) -> Result<(), CollectionMarksError> {
        // Locked in the order of their addresses first, as `keep` and `claim` lock them, so that
        // a removal of many rows never waits on either while it holds a row they wait on.
        let id = repository(repository_id)?;
        let digests = digests(addresses);
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        lock(self.statements, &mut transaction, id, &digests).await?;
        self.statements
            .query("delete from collection_marks where repository = $1 and address = any($2)")
            .bind(id)
            .bind(&digests)
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        transaction.commit().await.map_err(backend)?;
        Ok(())
    }

    async fn keep(
        &self,
        repository_id: RepositoryId,
        addresses: &[Address],
    ) -> Result<BTreeSet<Address>, CollectionMarksError> {
        let id = repository(repository_id)?;
        let digests = digests(addresses);
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        // The lock waits on a claim of the same row; the removal then passes a claimed row over,
        // and the last statement reads anew, so it sees the claim that won.
        lock(self.statements, &mut transaction, id, &digests).await?;
        self.statements
            .query(
                "delete from collection_marks \
                 where repository = $1 and address = any($2) and not claimed",
            )
            .bind(id)
            .bind(&digests)
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        let claimed = self
            .statements
            .query_scalar::<Vec<u8>>(
                "select address from collection_marks \
                 where repository = $1 and address = any($2) and claimed",
            )
            .bind(id)
            .bind(&digests)
            .fetch_all(&mut *transaction)
            .await
            .map_err(backend)?;
        transaction.commit().await.map_err(backend)?;
        Ok(addresses_set(claimed)?)
    }
}

/// Locks the marks of `digests` in `repository`, in the order of their addresses, for the rest of
/// `transaction`.
async fn lock(
    statements: Statements,
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    repository: i64,
    digests: &[Vec<u8>],
) -> Result<(), CollectionMarksError> {
    statements
        .query(
            "select 1 from collection_marks \
             where repository = $1 and address = any($2) \
             order by address for update",
        )
        .bind(repository)
        .bind(digests)
        .execute(&mut **transaction)
        .await
        .map_err(backend)?;
    Ok(())
}

fn addresses_set(rows: Vec<Vec<u8>>) -> Result<BTreeSet<Address>, CollectionMarksError> {
    Ok(addresses(rows)?.into_iter().collect())
}
