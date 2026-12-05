use std::collections::BTreeMap;

use app::domain::address::Address;
use app::domain::changeset::Change;
use app::domain::draft::{Draft, DraftId, Edit, Instance};
use app::domain::file::{File, FileKind};
use app::domain::path::Path;
use app::domain::principal::Principal;
use app::domain::repository::RepositoryId;
use app::port::driven::draft_store::{DraftStore, DraftStoreError, IdleDraft};
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The draft store in PostgreSQL.
pub struct PostgresDraftStore {
    pool: PgPool,
    statements: Statements,
}

impl PostgresDraftStore {
    /// A draft store over `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }
}

fn backend(error: impl ToString) -> DraftStoreError {
    DraftStoreError::Backend(error.to_string())
}

fn repository_column(repository: RepositoryId) -> Result<i64, DraftStoreError> {
    conversion::repository_column(repository).map_err(DraftStoreError::Backend)
}

/// A change as its `kind` and `content` columns.
fn change_columns(change: Change) -> (&'static str, Option<Vec<u8>>) {
    match change {
        Change::Deletion => ("deletion", None),
        Change::File(File {
            kind: FileKind::Regular,
            content,
        }) => ("regular", Some(content.digest().to_vec())),
        Change::File(File {
            kind: FileKind::Executable,
            content,
        }) => ("executable", Some(content.digest().to_vec())),
    }
}

fn change(kind: &str, content: Option<Vec<u8>>) -> Result<Change, String> {
    let kind = match kind {
        "deletion" => return Ok(Change::Deletion),
        "regular" => FileKind::Regular,
        "executable" => FileKind::Executable,
        other => return Err(format!("a stored change has the unknown kind {other:?}")),
    };
    let content = content.ok_or_else(|| "a stored file change has no content".to_owned())?;
    Ok(Change::File(File {
        kind,
        content: conversion::address(content)?,
    }))
}

/// A draft's identity, version, base, description and time of last record, and one of its
/// changes' path, kind and content; the change is null for a draft with none.
type Row = (
    i64,
    i64,
    Option<Vec<u8>>,
    String,
    i64,
    Option<Vec<u8>>,
    Option<String>,
    Option<Vec<u8>>,
);

#[async_trait::async_trait]
impl DraftStore for PostgresDraftStore {
    async fn open(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
        base: Option<Address>,
    ) -> Result<Draft, DraftStoreError> {
        // The no-op update keeps the base of a draft already held.
        self.statements
            .query(
                "insert into drafts (repository, issuer, subject, name, base) \
             values ($1, $2, $3, $4, $5) \
             on conflict (repository, issuer, subject, name) do update set name = drafts.name",
            )
            .bind(repository_column(repository)?)
            .bind(draft.principal.issuer())
            .bind(draft.principal.subject())
            .bind(draft.name.as_str())
            .bind(base.as_ref().map(|base| base.digest().as_slice()))
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        self.get(repository, draft).await
    }

    async fn describe(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
        description: String,
    ) -> Result<(), DraftStoreError> {
        let described = self
            .statements
            .query(
                "update drafts set description = $5 \
             where repository = $1 and issuer = $2 and subject = $3 and name = $4",
            )
            .bind(repository_column(repository)?)
            .bind(draft.principal.issuer())
            .bind(draft.principal.subject())
            .bind(draft.name.as_str())
            .bind(description)
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        if described == 0 {
            return Err(DraftStoreError::NotFound(draft.clone()));
        }
        Ok(())
    }

    async fn record(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
        instance: Instance,
        expected: u64,
        edits: BTreeMap<Path, Edit>,
    ) -> Result<(), DraftStoreError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let (id, version) = self
            .statements
            .query_as::<(i64, i64)>(
                "select id, version from drafts \
             where repository = $1 and issuer = $2 and subject = $3 and name = $4 \
             for update",
            )
            .bind(repository_column(repository)?)
            .bind(draft.principal.issuer())
            .bind(draft.principal.subject())
            .bind(draft.name.as_str())
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?
            .filter(|(id, _)| u64::try_from(*id).is_ok_and(|id| id == instance.get()))
            .ok_or_else(|| DraftStoreError::NotFound(draft.clone()))?;
        let version = u64::try_from(version).map_err(backend)?;
        if version != expected {
            return Err(DraftStoreError::Moved { current: version });
        }
        self.statements
            .query("update drafts set version = version + 1 where id = $1")
            .bind(id)
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        for (path, edit) in edits {
            match edit {
                Edit::Record(change) => {
                    let (kind, content) = change_columns(change);
                    self.statements
                        .query(
                            "insert into draft_changes (draft, path, kind, content) \
                         values ($1, $2, $3, $4) \
                         on conflict (draft, path) do update \
                         set kind = excluded.kind, content = excluded.content",
                        )
                        .bind(id)
                        .bind(conversion::path_column(&path))
                        .bind(kind)
                        .bind(content)
                        .execute(&mut *transaction)
                        .await
                        .map_err(backend)?;
                }
                Edit::Restore => {
                    self.statements
                        .query("delete from draft_changes where draft = $1 and path = $2")
                        .bind(id)
                        .bind(conversion::path_column(&path))
                        .execute(&mut *transaction)
                        .await
                        .map_err(backend)?;
                }
            }
        }
        transaction.commit().await.map_err(backend)
    }

    async fn get(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
    ) -> Result<Draft, DraftStoreError> {
        // One statement, so the base and the changes are from one snapshot; a draft with no
        // changes yields its row alone, with null change columns.
        let rows = self
            .statements
            .query_as::<Row>(
                "select d.id, d.version, d.base, d.description, \
             floor(extract(epoch from d.recorded_at))::bigint, c.path, c.kind, c.content \
             from drafts d \
             left join draft_changes c on c.draft = d.id \
             where d.repository = $1 and d.issuer = $2 and d.subject = $3 and d.name = $4",
            )
            .bind(repository_column(repository)?)
            .bind(draft.principal.issuer())
            .bind(draft.principal.subject())
            .bind(draft.name.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        let Some((id, version, base, description, recorded_at, ..)) = rows.first() else {
            return Err(DraftStoreError::NotFound(draft.clone()));
        };
        let base = base
            .clone()
            .map(conversion::address)
            .transpose()
            .map_err(DraftStoreError::Backend)?;
        let description = description.clone();
        let recorded_at = *recorded_at;
        let instance = Instance::new(u64::try_from(*id).map_err(backend)?);
        let version = u64::try_from(*version).map_err(backend)?;
        let mut changes = BTreeMap::new();
        for (.., path, kind, content) in rows {
            if let (Some(path), Some(kind)) = (path, kind) {
                changes.insert(
                    conversion::path(&path).map_err(DraftStoreError::Backend)?,
                    self::change(&kind, content).map_err(DraftStoreError::Backend)?,
                );
            }
        }
        Ok(Draft {
            instance,
            version,
            base,
            description,
            recorded_at,
            changes,
        })
    }

    async fn remove(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
        instance: Instance,
        expected: u64,
    ) -> Result<(), DraftStoreError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let (id, version) = self
            .statements
            .query_as::<(i64, i64)>(
                "select id, version from drafts \
             where repository = $1 and issuer = $2 and subject = $3 and name = $4 \
             for update",
            )
            .bind(repository_column(repository)?)
            .bind(draft.principal.issuer())
            .bind(draft.principal.subject())
            .bind(draft.name.as_str())
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?
            .filter(|(id, _)| u64::try_from(*id).is_ok_and(|id| id == instance.get()))
            .ok_or_else(|| DraftStoreError::NotFound(draft.clone()))?;
        let version = u64::try_from(version).map_err(backend)?;
        if version != expected {
            return Err(DraftStoreError::Moved { current: version });
        }
        self.statements
            .query("delete from drafts where id = $1")
            .bind(id)
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        transaction.commit().await.map_err(backend)
    }

    async fn idle(&self, before: i64) -> Result<Vec<IdleDraft>, DraftStoreError> {
        self.statements
            .query_as::<(i64, String, String, String, i64, i64)>(
                "select repository, issuer, subject, name, id, version from drafts \
             where recorded_at < to_timestamp($1) order by id",
            )
            .bind(before)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?
            .into_iter()
            .map(|(repository, issuer, subject, name, id, version)| {
                Ok(IdleDraft {
                    repository: conversion::repository(repository)
                        .map_err(DraftStoreError::Backend)?,
                    draft: DraftId {
                        principal: Principal::new(&issuer, &subject).map_err(backend)?,
                        name: name.parse().map_err(backend)?,
                    },
                    instance: Instance::new(u64::try_from(id).map_err(backend)?),
                    version: u64::try_from(version).map_err(backend)?,
                })
            })
            .collect()
    }
}
