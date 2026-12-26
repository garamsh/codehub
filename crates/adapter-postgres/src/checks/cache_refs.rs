use app::domain::checks::check::{CheckId, CheckScope};
use app::domain::checks::job::{CacheKey, CacheRef};
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::path::{Path, Prefix};
use app::domain::workspaces::draft::Instance;
use app::port::driven::checks::cache_refs::{CacheRefs, CacheRefsError};
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The cache refs in PostgreSQL.
pub struct PostgresCacheRefs {
    pool: PgPool,
    statements: Statements,
}

impl PostgresCacheRefs {
    /// Cache refs over `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }
}

fn backend(error: impl ToString) -> CacheRefsError {
    CacheRefsError::Backend(error.to_string())
}

/// The `bytea[]` of a check's scope: each prefix as `conversion::prefix_column` stores a folder,
/// in order.
fn scope_column(scope: &CheckScope) -> Vec<Vec<u8>> {
    scope.prefixes().map(conversion::prefix_column).collect()
}

/// The SHA-256 the key holds for a scope stored as `prefixes`: of their count and each one's
/// length and bytes, in order, so that no two scopes share it.
fn scope_digest(prefixes: &[Vec<u8>]) -> [u8; 32] {
    fn count(count: usize) -> [u8; 8] {
        u64::try_from(count).unwrap_or(u64::MAX).to_be_bytes()
    }
    let mut bytes = count(prefixes.len()).to_vec();
    for prefix in prefixes {
        bytes.extend_from_slice(&count(prefix.len()));
        bytes.extend_from_slice(prefix);
    }
    *Address::of(&bytes).digest()
}

/// The scope stored as `prefixes`.
fn scope(prefixes: &[Vec<u8>]) -> Result<CheckScope, String> {
    prefixes
        .iter()
        .map(|bytes| conversion::prefix(bytes))
        .collect::<Result<Vec<_>, _>>()
        .map(CheckScope::new)
}

/// The cache ref stored as `tree`, `changeset` and `declared`.
fn cache_ref(tree: Vec<u8>, changeset: Vec<u8>, declared: Vec<u8>) -> Result<CacheRef, String> {
    Ok(CacheRef {
        tree: conversion::address(tree)?,
        changeset: conversion::address(changeset)?,
        declared: conversion::address(declared)?,
    })
}

fn instance_column(instance: Instance) -> Result<i64, CacheRefsError> {
    i64::try_from(instance.get()).map_err(|_| {
        backend(format!(
            "workspace instance {instance} is outside the stored range"
        ))
    })
}

#[async_trait::async_trait]
impl CacheRefs for PostgresCacheRefs {
    async fn cache_ref(
        &self,
        repository: RepositoryId,
        key: &CacheKey,
    ) -> Result<Option<CacheRef>, CacheRefsError> {
        let row = self
            .statements
            .query_as::<(Vec<u8>, Vec<u8>, Vec<u8>)>(
                "select tree, changeset, declared from cache_refs \
             where repository = $1 and folder = $2 and check_name = $3 and scope_digest = $4 \
             and cache_path = $5",
            )
            .bind(conversion::repository_column(repository).map_err(backend)?)
            .bind(conversion::prefix_column(&key.check.folder))
            .bind(key.check.name.to_string())
            .bind(scope_digest(&scope_column(&key.scope)).as_slice())
            .bind(conversion::path_column(&key.path))
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?;
        row.map(|(tree, changeset, declared)| cache_ref(tree, changeset, declared))
            .transpose()
            .map_err(backend)
    }

    async fn advance_cache_ref(
        &self,
        repository: RepositoryId,
        key: &CacheKey,
        from: Option<Address>,
        to: CacheRef,
    ) -> Result<bool, CacheRefsError> {
        let repository = conversion::repository_column(repository).map_err(backend)?;
        let folder = conversion::prefix_column(&key.check.folder);
        let name = key.check.name.to_string();
        let scope = scope_column(&key.scope);
        let digest = scope_digest(&scope);
        let path = conversion::path_column(&key.path);
        let tree = to.tree.digest().as_slice();
        let changeset = to.changeset.digest().as_slice();
        let declared = to.declared.digest().as_slice();
        let moved = match from {
            None => {
                self.statements
                    .query(
                        "insert into cache_refs \
                     (repository, folder, check_name, scope_digest, cache_path, tree, changeset, \
                     declared, scope) \
                     values ($1, $2, $3, $4, $5, $6, $7, $8, $9) on conflict do nothing",
                    )
                    .bind(repository)
                    .bind(folder)
                    .bind(name)
                    .bind(digest.as_slice())
                    .bind(path)
                    .bind(tree)
                    .bind(changeset)
                    .bind(declared)
                    .bind(scope)
                    .execute(&self.pool)
                    .await
            }
            Some(from) => {
                self.statements
                    .query(
                        "update cache_refs \
                     set tree = $6, changeset = $7, declared = $8, updated_at = now() \
                     where repository = $1 and folder = $2 and check_name = $3 \
                     and scope_digest = $4 and cache_path = $5 and changeset = $9",
                    )
                    .bind(repository)
                    .bind(folder)
                    .bind(name)
                    .bind(digest.as_slice())
                    .bind(path)
                    .bind(tree)
                    .bind(changeset)
                    .bind(declared)
                    .bind(from.digest().as_slice())
                    .execute(&self.pool)
                    .await
            }
        }
        .map_err(backend)?
        .rows_affected();
        Ok(moved == 1)
    }

    async fn folder_cache_refs(
        &self,
        repository: RepositoryId,
        folder: &Prefix,
        path: &Path,
    ) -> Result<Vec<(CacheKey, CacheRef)>, CacheRefsError> {
        let rows = self
            .statements
            .query_as::<(String, Vec<Vec<u8>>, Vec<u8>, Vec<u8>, Vec<u8>)>(
                "select check_name, scope, tree, changeset, declared from cache_refs \
             where repository = $1 and folder = $2 and cache_path = $3",
            )
            .bind(conversion::repository_column(repository).map_err(backend)?)
            .bind(conversion::prefix_column(folder))
            .bind(conversion::path_column(path))
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        let mut refs = rows
            .into_iter()
            .map(|(name, prefixes, tree, changeset, declared)| {
                let key = CacheKey {
                    check: CheckId {
                        folder: folder.clone(),
                        name: name
                            .parse()
                            .map_err(|error| format!("a stored check name is invalid: {error}"))?,
                    },
                    scope: scope(&prefixes)?,
                    path: path.clone(),
                };
                Ok::<_, String>((key, cache_ref(tree, changeset, declared)?))
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(backend)?;
        // The keys' order, which the database's order of a name or of a scope's bytes is not.
        refs.sort_by(|(one, _), (other, _)| one.cmp(other));
        Ok(refs)
    }

    async fn workspace_cache_ref(
        &self,
        repository: RepositoryId,
        instance: Instance,
        path: &Path,
    ) -> Result<Option<Address>, CacheRefsError> {
        let tree = self
            .statements
            .query_scalar::<Vec<u8>>(
                "select tree from workspace_cache_refs \
             where repository = $1 and instance = $2 and cache_path = $3",
            )
            .bind(conversion::repository_column(repository).map_err(backend)?)
            .bind(instance_column(instance)?)
            .bind(conversion::path_column(path))
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?;
        tree.map(conversion::address).transpose().map_err(backend)
    }

    async fn create_workspace_cache_ref(
        &self,
        repository: RepositoryId,
        instance: Instance,
        path: &Path,
        tree: Address,
    ) -> Result<bool, CacheRefsError> {
        let created = self
            .statements
            .query(
                "insert into workspace_cache_refs (repository, instance, cache_path, tree) \
             values ($1, $2, $3, $4) on conflict do nothing",
            )
            .bind(conversion::repository_column(repository).map_err(backend)?)
            .bind(instance_column(instance)?)
            .bind(conversion::path_column(path))
            .bind(tree.digest().as_slice())
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        Ok(created == 1)
    }

    async fn move_workspace_cache_ref(
        &self,
        repository: RepositoryId,
        instance: Instance,
        path: &Path,
        from: Address,
        to: Address,
    ) -> Result<bool, CacheRefsError> {
        let moved = self
            .statements
            .query(
                "update workspace_cache_refs set tree = $4, updated_at = now() \
             where repository = $1 and instance = $2 and cache_path = $3 and tree = $5",
            )
            .bind(conversion::repository_column(repository).map_err(backend)?)
            .bind(instance_column(instance)?)
            .bind(conversion::path_column(path))
            .bind(to.digest().as_slice())
            .bind(from.digest().as_slice())
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        Ok(moved == 1)
    }

    async fn remove_workspace_cache_refs(
        &self,
        repository: RepositoryId,
        instance: Instance,
    ) -> Result<(), CacheRefsError> {
        self.statements
            .query("delete from workspace_cache_refs where repository = $1 and instance = $2")
            .bind(conversion::repository_column(repository).map_err(backend)?)
            .bind(instance_column(instance)?)
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn trees(&self, repository: RepositoryId) -> Result<Vec<Address>, CacheRefsError> {
        self.statements
            .query_scalar::<Vec<u8>>(
                "select tree from cache_refs where repository = $1 \
                 union select tree from workspace_cache_refs where repository = $1",
            )
            .bind(conversion::repository_column(repository).map_err(backend)?)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?
            .into_iter()
            .map(|tree| conversion::address(tree).map_err(backend))
            .collect()
    }
}
