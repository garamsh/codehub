use app::domain::ledger::release::{ReleaseName, ReleaseRef};
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::port::driven::ledger::release_refs::{ReleaseRefs, ReleaseRefsError};
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The class of the transaction-scoped advisory lock a creation takes on its repository, in the
/// two-key space, so that of two names that nest, created at once, the second sees the first.
const CREATE_LOCK: i32 = 0x0D17_0002;

/// The release refs in PostgreSQL. A ref changes in one statement that names what it must still
/// be, so of two changes from the same state one finds nothing to change. A creation holds its
/// repository's lock while it looks for a name that nests with the new one and inserts it.
pub struct PostgresReleaseRefs {
    pool: PgPool,
    statements: Statements,
}

impl PostgresReleaseRefs {
    /// Release refs over `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }

    /// What a change that found no row to change answers.
    async fn moved(&self, repository: RepositoryId, name: &ReleaseName) -> ReleaseRefsError {
        match self.get(repository, name).await {
            Ok(held) => ReleaseRefsError::Moved {
                current: held.map(|held| held.target),
            },
            Err(error) => error,
        }
    }
}

fn backend(error: impl ToString) -> ReleaseRefsError {
    ReleaseRefsError::Backend(error.to_string())
}

fn repository_column(repository: RepositoryId) -> Result<i64, ReleaseRefsError> {
    conversion::repository_column(repository).map_err(ReleaseRefsError::Backend)
}

fn release(
    name: &str,
    target: Vec<u8>,
    folder: Option<Vec<u8>>,
) -> Result<ReleaseRef, ReleaseRefsError> {
    Ok(ReleaseRef {
        name: name.parse().map_err(backend)?,
        target: conversion::address(target).map_err(backend)?,
        folder: folder
            .map(|folder| conversion::path(&folder))
            .transpose()
            .map_err(backend)?,
    })
}

#[async_trait::async_trait]
impl ReleaseRefs for PostgresReleaseRefs {
    async fn list(&self, repository: RepositoryId) -> Result<Vec<ReleaseRef>, ReleaseRefsError> {
        self.statements
            .query_as::<(String, Vec<u8>, Option<Vec<u8>>)>(
                "select name, target, folder from release_refs \
                 where repository = $1 order by name collate \"C\"",
            )
            .bind(repository_column(repository)?)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?
            .into_iter()
            .map(|(name, target, folder)| release(&name, target, folder))
            .collect()
    }

    async fn get(
        &self,
        repository: RepositoryId,
        name: &ReleaseName,
    ) -> Result<Option<ReleaseRef>, ReleaseRefsError> {
        self.statements
            .query_as::<(Vec<u8>, Option<Vec<u8>>)>(
                "select target, folder from release_refs where repository = $1 and name = $2",
            )
            .bind(repository_column(repository)?)
            .bind(name.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?
            .map(|(target, folder)| release(name.as_str(), target, folder))
            .transpose()
    }

    async fn create(
        &self,
        repository: RepositoryId,
        created: &ReleaseRef,
    ) -> Result<(), ReleaseRefsError> {
        let column = repository_column(repository)?;
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        self.statements
            .query("select pg_advisory_xact_lock($1, ($2 % 2147483648)::int4)")
            .bind(CREATE_LOCK)
            .bind(column)
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        let nested = self
            .statements
            .query_scalar::<String>(
                "select name from release_refs where repository = $1 \
                 and (starts_with(name, $2 || '/') or starts_with($2, name || '/')) \
                 order by name collate \"C\" limit 1",
            )
            .bind(column)
            .bind(created.name.as_str())
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?;
        if let Some(held) = nested {
            return Err(ReleaseRefsError::Nested(held.parse().map_err(backend)?));
        }
        let rows = self
            .statements
            .query(
                "insert into release_refs (repository, name, target, folder) \
                 values ($1, $2, $3, $4) on conflict (repository, name) do nothing",
            )
            .bind(column)
            .bind(created.name.as_str())
            .bind(created.target.digest().as_slice())
            .bind(created.folder.as_ref().map(conversion::path_column))
            .execute(&mut *transaction)
            .await
            .map_err(backend)?
            .rows_affected();
        transaction.commit().await.map_err(backend)?;
        if rows == 1 {
            return Ok(());
        }
        Err(self.moved(repository, &created.name).await)
    }

    async fn advance(
        &self,
        repository: RepositoryId,
        expected: &ReleaseRef,
        target: Address,
    ) -> Result<(), ReleaseRefsError> {
        let rows = self
            .statements
            .query(
                "update release_refs set target = $3 where repository = $1 and name = $2 \
                 and target = $4 and folder is not distinct from $5",
            )
            .bind(repository_column(repository)?)
            .bind(expected.name.as_str())
            .bind(target.digest().as_slice())
            .bind(expected.target.digest().as_slice())
            .bind(expected.folder.as_ref().map(conversion::path_column))
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        if rows == 1 {
            return Ok(());
        }
        Err(self.moved(repository, &expected.name).await)
    }

    async fn delete(
        &self,
        repository: RepositoryId,
        name: &ReleaseName,
        expected: Address,
    ) -> Result<(), ReleaseRefsError> {
        let rows = self
            .statements
            .query("delete from release_refs where repository = $1 and name = $2 and target = $3")
            .bind(repository_column(repository)?)
            .bind(name.as_str())
            .bind(expected.digest().as_slice())
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        if rows == 1 {
            return Ok(());
        }
        Err(self.moved(repository, name).await)
    }
}
