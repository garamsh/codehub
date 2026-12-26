use std::collections::BTreeSet;

use app::domain::source::address::Address;
use app::domain::source::draft::DraftId;
use app::domain::source::upload::{HeldBy, UploadId};
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::source::content_holds::{
    ContentHolds, ContentHoldsError, GrantedUpload, UploadGrant,
};
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The grants and holds in PostgreSQL: a row of `upload_grants` for each upload granted and one of
/// `content_holds` for each content a holder holds (migration 0049). A holder is stored as a
/// principal and a draft's name, or as a job.
pub struct PostgresContentHolds {
    pool: PgPool,
    statements: Statements,
}

impl PostgresContentHolds {
    /// The grants and holds of the repositories in `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }
}

fn backend(error: impl ToString) -> ContentHoldsError {
    ContentHoldsError(error.to_string())
}

fn repository(repository: RepositoryId) -> Result<i64, ContentHoldsError> {
    conversion::repository_column(repository).map_err(backend)
}

/// The `principal`, `draft` and `job` columns a holder is stored in.
struct Holder {
    principal: Option<String>,
    draft: Option<String>,
    job: Option<i64>,
}

fn holder(held_by: &HeldBy) -> Result<Holder, ContentHoldsError> {
    Ok(match held_by {
        HeldBy::Draft(draft) => Holder {
            principal: Some(conversion::principal_column(draft.principal)),
            draft: Some(draft.name.to_string()),
            job: None,
        },
        HeldBy::Job(job) => Holder {
            principal: None,
            draft: None,
            job: Some(conversion::number_column(job.value(), "job").map_err(backend)?),
        },
    })
}

/// The holder stored in the `principal`, `draft` and `job` columns.
fn held_by(
    principal: Option<String>,
    draft: Option<String>,
    job: Option<i64>,
) -> Result<HeldBy, ContentHoldsError> {
    match (principal, draft, job) {
        (Some(principal), Some(draft), None) => Ok(HeldBy::Draft(DraftId {
            principal: conversion::principal(&principal).map_err(backend)?,
            name: draft.parse().map_err(backend)?,
        })),
        (None, None, Some(job)) => Ok(HeldBy::Job(conversion::job(job).map_err(backend)?)),
        _ => Err(backend("a stored holder is neither a draft nor a job")),
    }
}

fn digests(addresses: &[Address]) -> Vec<Vec<u8>> {
    addresses
        .iter()
        .map(|address| address.digest().to_vec())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn ids(uploads: &[UploadId]) -> Vec<Vec<u8>> {
    uploads
        .iter()
        .map(|upload| upload.bytes().to_vec())
        .collect()
}

fn upload(bytes: &[u8]) -> Result<UploadId, ContentHoldsError> {
    <[u8; 16]>::try_from(bytes)
        .map(UploadId::from_bytes)
        .map_err(|_| backend("a stored upload id is not 16 bytes"))
}

fn address(bytes: Vec<u8>) -> Result<Address, ContentHoldsError> {
    conversion::address(bytes).map_err(backend)
}

/// The statement `$head`, then a match of the holder's columns against `$2`, `$3` and `$4`, then
/// `$tail`.
macro_rules! of_holder {
    ($head:literal, $tail:literal) => {
        concat!(
            $head,
            " principal is not distinct from $2::uuid \
             and draft is not distinct from $3 and job is not distinct from $4 ",
            $tail
        )
    };
}

#[async_trait::async_trait]
impl ContentHolds for PostgresContentHolds {
    async fn grant(
        &self,
        repository_id: RepositoryId,
        grants: &[UploadGrant],
    ) -> Result<(), ContentHoldsError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        for grant in grants {
            let holder = holder(&grant.held_by)?;
            self.statements
                .query(
                    "insert into upload_grants \
                     (repository, id, principal, draft, job, address, size, expires_at) \
                     values ($1, $2, $3::uuid, $4, $5, $6, $7, $8)",
                )
                .bind(repository(repository_id)?)
                .bind(grant.upload.bytes().to_vec())
                .bind(holder.principal)
                .bind(holder.draft)
                .bind(holder.job)
                .bind(grant.address.digest().to_vec())
                .bind(conversion::number_column(grant.size, "size").map_err(backend)?)
                .bind(grant.expires_at)
                .execute(&mut *transaction)
                .await
                .map_err(backend)?;
        }
        transaction.commit().await.map_err(backend)
    }

    async fn granted(
        &self,
        repository_id: RepositoryId,
        held_by: &HeldBy,
        uploads: &[UploadId],
    ) -> Result<Vec<GrantedUpload>, ContentHoldsError> {
        let holder = holder(held_by)?;
        let rows = self
            .statements
            .query_as::<(Vec<u8>, Vec<u8>, i64)>(of_holder!(
                "select id, address, size from upload_grants where repository = $1 and",
                "and id = any($5)"
            ))
            .bind(repository(repository_id)?)
            .bind(holder.principal)
            .bind(holder.draft)
            .bind(holder.job)
            .bind(ids(uploads))
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        rows.into_iter()
            .map(|(id, digest, size)| {
                Ok(GrantedUpload {
                    upload: upload(&id)?,
                    address: address(digest)?,
                    size: u64::try_from(size).map_err(backend)?,
                })
            })
            .collect()
    }

    async fn hold(
        &self,
        repository_id: RepositoryId,
        held_by: &HeldBy,
        addresses: &[Address],
        now: i64,
    ) -> Result<(), ContentHoldsError> {
        let holder = holder(held_by)?;
        self.statements
            .query(
                "insert into content_holds \
                 (repository, principal, draft, job, address, accepted_at) \
                 select $1, $2::uuid, $3, $4, address, $6 from unnest($5::bytea[]) address \
                 on conflict (repository, principal, draft, job, address) do update \
                 set accepted_at = greatest(content_holds.accepted_at, excluded.accepted_at)",
            )
            .bind(repository(repository_id)?)
            .bind(holder.principal)
            .bind(holder.draft)
            .bind(holder.job)
            .bind(digests(addresses))
            .bind(now)
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn held(
        &self,
        repository_id: RepositoryId,
        held_by: &HeldBy,
        addresses: &[Address],
    ) -> Result<BTreeSet<Address>, ContentHoldsError> {
        let holder = holder(held_by)?;
        let rows = self
            .statements
            .query_scalar::<Vec<u8>>(of_holder!(
                "select address from content_holds where repository = $1 and",
                "and address = any($5)"
            ))
            .bind(repository(repository_id)?)
            .bind(holder.principal)
            .bind(holder.draft)
            .bind(holder.job)
            .bind(digests(addresses))
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        rows.into_iter().map(address).collect()
    }

    async fn holds(&self, repository_id: RepositoryId) -> Result<Vec<Address>, ContentHoldsError> {
        let rows = self
            .statements
            .query_scalar::<Vec<u8>>(
                "select distinct address from content_holds where repository = $1",
            )
            .bind(repository(repository_id)?)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        rows.into_iter().map(address).collect()
    }

    async fn abandoned(
        &self,
        before: i64,
        limit: usize,
    ) -> Result<Vec<(RepositoryId, UploadId)>, ContentHoldsError> {
        let rows = self
            .statements
            .query_as::<(i64, Vec<u8>)>(
                "select repository, id from upload_grants where expires_at < $1 \
                 order by expires_at, repository, id limit $2",
            )
            .bind(before)
            .bind(i64::try_from(limit).map_err(backend)?)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        rows.into_iter()
            .map(|(id, bytes)| {
                Ok((
                    conversion::repository(id).map_err(backend)?,
                    upload(&bytes)?,
                ))
            })
            .collect()
    }

    async fn forget(
        &self,
        repository_id: RepositoryId,
        uploads: &[UploadId],
    ) -> Result<(), ContentHoldsError> {
        self.statements
            .query("delete from upload_grants where repository = $1 and id = any($2)")
            .bind(repository(repository_id)?)
            .bind(ids(uploads))
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn holders(&self, before: i64) -> Result<Vec<(RepositoryId, HeldBy)>, ContentHoldsError> {
        let rows = self
            .statements
            .query_as::<(i64, Option<String>, Option<String>, Option<i64>)>(
                "select distinct repository, principal::text, draft, job from content_holds \
                 where accepted_at < $1",
            )
            .bind(before)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        rows.into_iter()
            .map(|(id, principal, draft, job)| {
                Ok((
                    conversion::repository(id).map_err(backend)?,
                    held_by(principal, draft, job)?,
                ))
            })
            .collect()
    }

    async fn release(
        &self,
        repository_id: RepositoryId,
        held_by: &HeldBy,
        before: i64,
    ) -> Result<u64, ContentHoldsError> {
        let holder = holder(held_by)?;
        Ok(self
            .statements
            .query(of_holder!(
                "delete from content_holds where repository = $1 and",
                "and accepted_at < $5"
            ))
            .bind(repository(repository_id)?)
            .bind(holder.principal)
            .bind(holder.draft)
            .bind(holder.job)
            .bind(before)
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected())
    }
}
