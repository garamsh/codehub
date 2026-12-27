use std::collections::BTreeSet;

use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::upload::{HeldBy, RegisteredFileId, UploadId};
use app::domain::workspaces::draft::DraftId;
use app::port::driven::store::content_holds::{
    ClaimedRegistration, ContentHolds, ContentHoldsError, GrantedUpload, Registered, Registration,
    UploadGrant,
};
use chunking::ChunkList;
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The grants and holds in PostgreSQL: a row of `upload_grants` for each upload granted and one of
/// `content_holds` for each content a holder holds (migration 0049), and one of `chunked_files` for
/// each file a holder registered (migration 0050). A holder is stored as a principal and a draft's
/// name, or as a job.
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

/// Where a registration stands, from its `sha256`, `missing` and `refused` columns.
fn registered(
    sha256: Option<Vec<u8>>,
    missing: Option<Vec<u8>>,
    refused: Option<String>,
) -> Result<Registered, ContentHoldsError> {
    match (sha256, missing, refused) {
        (Some(sha256), None, None) => <[u8; 32]>::try_from(sha256.as_slice())
            .map(Registered::Named)
            .map_err(|_| backend("a stored SHA-256 is not 32 bytes")),
        (None, Some(missing), None) => {
            let (digests, rest) = missing.as_chunks::<32>();
            if !rest.is_empty() {
                return Err(backend("stored missing chunks are not 32 bytes each"));
            }
            Ok(Registered::Missing(
                digests
                    .iter()
                    .map(|digest| Address::from_digest(*digest))
                    .collect(),
            ))
        }
        (None, None, Some(reason)) => Ok(Registered::Refused(reason)),
        (None, None, None) => Ok(Registered::Pending),
        _ => Err(backend("a registration is stored as more than one outcome")),
    }
}

/// The `sha256`, `missing` and `refused` columns of `outcome`.
type OutcomeColumns = (Option<Vec<u8>>, Option<Vec<u8>>, Option<String>);

fn outcome_columns(outcome: &Registered) -> OutcomeColumns {
    match outcome {
        Registered::Pending => (None, None, None),
        Registered::Missing(addresses) => (
            None,
            Some(
                addresses
                    .iter()
                    .flat_map(|address| *address.digest())
                    .collect(),
            ),
            None,
        ),
        Registered::Refused(reason) => (None, None, Some(reason.clone())),
        Registered::Named(sha256) => (Some(sha256.to_vec()), None, None),
    }
}

fn registered_file(bytes: &[u8]) -> Result<RegisteredFileId, ContentHoldsError> {
    <[u8; 16]>::try_from(bytes)
        .map(RegisteredFileId::from_bytes)
        .map_err(|_| backend("a stored registration id is not 16 bytes"))
}

/// The statement `$head`, then a match of `$holder`'s columns against `$2`, `$3` and `$4`, then
/// `$tail`. Each kind of holder has a text of its own, comparing with `=` and `is null`, which an
/// index on the columns answers, where `is not distinct from` reads every holder's rows. The
/// parameters a kind holds nothing in are still named, so that both kinds bind alike.
macro_rules! of_holder {
    ($holder:expr, $head:literal, $tail:literal) => {
        if $holder.job.is_none() {
            concat!(
                $head,
                " principal = $2::uuid and draft = $3 and job is null and $4::bigint is null ",
                $tail
            )
        } else {
            concat!(
                $head,
                " principal is null and draft is null and job = $4 \
                 and $2::uuid is null and $3::text is null ",
                $tail
            )
        }
    };
}

/// The assignment of `$column` on a registration's conflict: `$anew` where the row takes what was
/// found now, as [`ContentHolds::register`] says, with `$12` whether the holder holds the list, and
/// `$kept` otherwise.
macro_rules! anew {
    ($column:literal, $anew:literal, $kept:literal) => {
        concat!(
            $column,
            " = case when chunked_files.missing is not null \
             or (chunked_files.refused is not null and chunked_files.size <> excluded.size) \
             or (chunked_files.sha256 is not null and not $12) then ",
            $anew,
            " else ",
            $kept,
            " end"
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
                holder,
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

    async fn uploads_of(
        &self,
        repository_id: RepositoryId,
        held_by: &HeldBy,
        addresses: &[Address],
    ) -> Result<Vec<UploadGrant>, ContentHoldsError> {
        let holder = holder(held_by)?;
        let rows = self
            .statements
            .query_as::<(Vec<u8>, Vec<u8>, i64, i64)>(of_holder!(
                holder,
                "select id, address, size, expires_at from upload_grants where repository = $1 and",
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
        rows.into_iter()
            .map(|(id, digest, size, expires_at)| {
                Ok(UploadGrant {
                    upload: upload(&id)?,
                    held_by: held_by.clone(),
                    address: address(digest)?,
                    size: u64::try_from(size).map_err(backend)?,
                    expires_at,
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
                holder,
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
                "select g.repository, g.id from upload_grants g where g.expires_at < $1 \
                 and not exists (select 1 from chunked_files f \
                     where f.repository = g.repository and f.list = g.kept_for \
                     and f.principal is not distinct from g.principal \
                     and f.draft is not distinct from g.draft and f.job is not distinct from g.job \
                     and f.sha256 is null and f.missing is null and f.refused is null) \
                 order by g.expires_at, g.repository, g.id limit $2",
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

    async fn register(
        &self,
        repository_id: RepositoryId,
        registration: &Registration,
        size: u64,
        found: &Registered,
        kept: &[UploadId],
        now: i64,
    ) -> Result<(RegisteredFileId, Registered), ContentHoldsError> {
        let holder = holder(&registration.held_by)?;
        let encoded = registration.list.encode();
        let list = Address::of(&encoded).digest().to_vec();
        let (_, missing, refused) = outcome_columns(found);
        let size = i64::try_from(size).map_err(backend)?;
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        // A named file's list is held anew with the registration, so that it outlives the
        // holder's holds no sooner than the registration does.
        let list_held = self
            .statements
            .query(of_holder!(
                holder,
                "update content_holds set accepted_at = greatest(accepted_at, $6) \
                 where repository = $1 and",
                "and address = $5"
            ))
            .bind(repository(repository_id)?)
            .bind(holder.principal.clone())
            .bind(holder.draft.clone())
            .bind(holder.job)
            .bind(list.clone())
            .bind(now)
            .execute(&mut *transaction)
            .await
            .map_err(backend)?
            .rows_affected()
            > 0;
        // A row found missing, refused at another stated size, or named with its list no longer
        // held takes what was found now; any other stands as it was.
        let (id, sha256, missing, refused) = self
            .statements
            .query_as::<(Vec<u8>, Option<Vec<u8>>, Option<Vec<u8>>, Option<String>)>(concat!(
                "insert into chunked_files (repository, id, principal, draft, job, list, chunks, \
                     size, missing, refused, registered_at) \
                 values ($1, $2, $3::uuid, $4, $5, $6, $7, $8, $9, $10, $11) \
                 on conflict (repository, principal, draft, job, list) do update \
                 set registered_at = greatest(chunked_files.registered_at, excluded.registered_at), ",
                anew!("size", "excluded.size", "chunked_files.size"),
                ", ",
                anew!("claimed_until", "null", "chunked_files.claimed_until"),
                ", ",
                anew!("sha256", "null", "chunked_files.sha256"),
                ", ",
                anew!("missing", "excluded.missing", "chunked_files.missing"),
                ", ",
                anew!("refused", "excluded.refused", "chunked_files.refused"),
                " returning id, sha256, missing, refused"
            ))
            .bind(repository(repository_id)?)
            .bind(registration.id.bytes().to_vec())
            .bind(holder.principal.clone())
            .bind(holder.draft.clone())
            .bind(holder.job)
            .bind(list.clone())
            .bind(encoded)
            .bind(size)
            .bind(missing)
            .bind(refused)
            .bind(now)
            .bind(list_held)
            .fetch_one(&mut *transaction)
            .await
            .map_err(backend)?;
        let answer = (registered_file(&id)?, registered(sha256, missing, refused)?);
        if answer.1 == Registered::Pending && !kept.is_empty() {
            self.statements
                .query(of_holder!(
                    holder,
                    "update upload_grants set kept_for = $6 where repository = $1 and",
                    "and id = any($5)"
                ))
                .bind(repository(repository_id)?)
                .bind(holder.principal)
                .bind(holder.draft)
                .bind(holder.job)
                .bind(ids(kept))
                .bind(list)
                .execute(&mut *transaction)
                .await
                .map_err(backend)?;
        }
        transaction.commit().await.map_err(backend)?;
        Ok(answer)
    }

    async fn registration(
        &self,
        repository_id: RepositoryId,
        id: RegisteredFileId,
    ) -> Result<Option<(HeldBy, Registered)>, ContentHoldsError> {
        type Row = (
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<Vec<u8>>,
            Option<Vec<u8>>,
            Option<String>,
        );
        let row = self
            .statements
            .query_as::<Row>(
                "select principal::text, draft, job, sha256, missing, refused from chunked_files \
                 where repository = $1 and id = $2",
            )
            .bind(repository(repository_id)?)
            .bind(id.bytes().to_vec())
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?;
        row.map(|(principal, draft, job, sha256, missing, refused)| {
            Ok((
                held_by(principal, draft, job)?,
                registered(sha256, missing, refused)?,
            ))
        })
        .transpose()
    }

    async fn named(
        &self,
        repository_id: RepositoryId,
        held_by: &HeldBy,
        lists: &[Address],
    ) -> Result<BTreeSet<Address>, ContentHoldsError> {
        let holder = holder(held_by)?;
        let rows = self
            .statements
            .query_scalar::<Vec<u8>>(of_holder!(
                holder,
                "select list from chunked_files where repository = $1 and",
                "and list = any($5) and sha256 is not null"
            ))
            .bind(repository(repository_id)?)
            .bind(holder.principal)
            .bind(holder.draft)
            .bind(holder.job)
            .bind(digests(lists))
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        rows.into_iter().map(address).collect()
    }

    async fn claim_registration(
        &self,
        now: i64,
        until: i64,
    ) -> Result<Option<ClaimedRegistration>, ContentHoldsError> {
        type ClaimRow = (
            i64,
            Vec<u8>,
            Option<String>,
            Option<String>,
            Option<i64>,
            Vec<u8>,
            i64,
        );
        let row = self
            .statements
            .query_as::<ClaimRow>(
                "update chunked_files set claimed_until = $2, attempt = attempt + 1 \
                 where ctid = (select ctid from chunked_files \
                     where sha256 is null and missing is null and refused is null \
                     and (claimed_until is null or claimed_until < $1) \
                     order by claimed_until nulls first, registered_at \
                     limit 1 for update skip locked) \
                 returning repository, id, principal::text, draft, job, chunks, attempt",
            )
            .bind(now)
            .bind(until)
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?;
        row.map(
            |(repository_id, id, principal, draft, job, chunks, attempt)| {
                Ok(ClaimedRegistration {
                    repository: conversion::repository(repository_id).map_err(backend)?,
                    registration: Registration {
                        id: registered_file(&id)?,
                        held_by: held_by(principal, draft, job)?,
                        list: ChunkList::decode(&chunks).map_err(backend)?,
                    },
                    attempt,
                })
            },
        )
        .transpose()
    }

    async fn renew_registration(
        &self,
        claimed: &ClaimedRegistration,
        until: i64,
    ) -> Result<bool, ContentHoldsError> {
        let holder = holder(&claimed.registration.held_by)?;
        Ok(self
            .statements
            .query(of_holder!(
                holder,
                "update chunked_files set claimed_until = $7 where repository = $1 and",
                "and list = $5 and attempt = $6 \
                 and sha256 is null and missing is null and refused is null"
            ))
            .bind(repository(claimed.repository)?)
            .bind(holder.principal)
            .bind(holder.draft)
            .bind(holder.job)
            .bind(claimed.registration.address().digest().to_vec())
            .bind(claimed.attempt)
            .bind(until)
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected()
            == 1)
    }

    async fn keep_file_sha256(
        &self,
        repository_id: RepositoryId,
        list: Address,
        sha256: [u8; 32],
    ) -> Result<(), ContentHoldsError> {
        self.statements
            .query(
                "insert into store.chunk_list_sha256 (repository, list, sha256) \
                 values ($1, $2, $3) on conflict do nothing",
            )
            .bind(repository(repository_id)?)
            .bind(list.digest().to_vec())
            .bind(sha256.to_vec())
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn file_sha256(
        &self,
        repository_id: RepositoryId,
        list: Address,
    ) -> Result<Option<[u8; 32]>, ContentHoldsError> {
        self.statements
            .query_as::<(Vec<u8>,)>(
                "select sha256 from store.chunk_list_sha256 where repository = $1 and list = $2",
            )
            .bind(repository(repository_id)?)
            .bind(list.digest().to_vec())
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?
            .map(|(sha256,)| <[u8; 32]>::try_from(sha256.as_slice()).map_err(backend))
            .transpose()
    }

    async fn finish_registration(
        &self,
        claimed: &ClaimedRegistration,
        outcome: &Registered,
        until: i64,
    ) -> Result<bool, ContentHoldsError> {
        let holder = holder(&claimed.registration.held_by)?;
        let (sha256, missing, refused) = outcome_columns(outcome);
        Ok(self
            .statements
            .query(of_holder!(
                holder,
                "update chunked_files \
                 set sha256 = $7, missing = $8, refused = $9, claimed_until = $10 \
                 where repository = $1 and",
                "and list = $5 and attempt = $6 \
                 and sha256 is null and missing is null and refused is null"
            ))
            .bind(repository(claimed.repository)?)
            .bind(holder.principal)
            .bind(holder.draft)
            .bind(holder.job)
            .bind(claimed.registration.address().digest().to_vec())
            .bind(claimed.attempt)
            .bind(sha256)
            .bind(missing)
            .bind(refused)
            .bind(until)
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected()
            == 1)
    }

    async fn holders(&self, before: i64) -> Result<Vec<(RepositoryId, HeldBy)>, ContentHoldsError> {
        let rows = self
            .statements
            .query_as::<(i64, Option<String>, Option<String>, Option<i64>)>(
                "select repository, principal::text, draft, job from content_holds \
                 where accepted_at < $1 \
                 union select repository, principal::text, draft, job from chunked_files \
                 where registered_at < $1",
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
        self.statements
            .query(of_holder!(
                holder,
                "delete from chunked_files where repository = $1 and",
                "and registered_at < $5"
            ))
            .bind(repository(repository_id)?)
            .bind(holder.principal.clone())
            .bind(holder.draft.clone())
            .bind(holder.job)
            .bind(before)
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(self
            .statements
            .query(of_holder!(
                holder,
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
