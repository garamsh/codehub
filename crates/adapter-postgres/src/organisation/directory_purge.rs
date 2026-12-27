use app::domain::organisation::name::OrganisationName;
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::organisation::directory_purge::{
    Claim, ClaimToken, Condemned, DirectoryPurge, DirectoryPurgeError, DueBefore,
};
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The most rows of one table one statement removes.
macro_rules! batch {
    ($table:literal) => {
        concat!(
            "delete from ",
            $table,
            " where ctid = any(array(select ctid from ",
            $table,
            " where repository = $1 limit 1000))"
        )
    };
}

/// Removes the pool made for a repository's own runners, and what is registered in it: once an
/// administrator changed its rules, those registrations no longer name the repository. A pool that
/// has come to admit another repository stays, since that one's jobs run in it.
const REMOVE_POOL: &str = "with own as ( \
         select p.id from runner_pools p join repositories r on r.organisation = p.organisation \
         where r.id = $1 and p.name = 'repository-' || r.id and p.repositories <@ array[r.id] \
         for update of p), \
     registered as ( \
         delete from runner_registrations where pool in (select id from own)) \
     delete from runner_pools where id in (select id from own)";

/// A statement for each table holding a repository's rows, a table before those it refers to.
/// `draft_changes` goes with its drafts. The directory outbox stays: the deletion it holds may not
/// have been delivered yet. The history of permissions stays too (ADR 0117).
const REMOVALS: [&str; 44] = [
    batch!("upload_grants"),
    batch!("chunked_files"),
    batch!("content_holds"),
    batch!("store.chunk_list_sha256"),
    batch!("collection_marks"),
    batch!("revert_reservations"),
    batch!("npm_dist_tags"),
    batch!("npm_versions"),
    batch!("npm_packages"),
    batch!("jobs"),
    batch!("runs"),
    batch!("runner_registrations"),
    REMOVE_POOL,
    batch!("grants"),
    batch!("team_grants"),
    batch!("public_repositories"),
    batch!("job_secrets"),
    batch!("cache_refs"),
    batch!("workspace_cache_refs"),
    batch!("drafts"),
    batch!("folder_refs"),
    batch!("release_refs"),
    batch!("owed_checks"),
    batch!("check_positions"),
    batch!("refs"),
    batch!("tree_roots"),
    batch!("trees"),
    batch!("file_version_entries"),
    batch!("file_version_sets"),
    batch!("file_version_nodes"),
    batch!("blames"),
    batch!("changeset_skips"),
    batch!("changesets"),
    batch!("ledger.move_filled"),
    batch!("ledger.moves"),
    batch!("ledger.refs"),
    batch!("ledger.removals"),
    batch!("ledger.bodies"),
    batch!("ledger.versions"),
    batch!("ledger.statements"),
    batch!("ledger.edits"),
    batch!("ledger.sessions"),
    batch!("ledger.changes"),
    batch!("ledger.attempts"),
];

/// The purge in PostgreSQL. A claim is the `purge_lease_expires_at` of a repository or an
/// organisation, which the directory's undeletion refuses once it is set, and its token the
/// `purge_claim` beside it, a value the sequence `purge_claims` gives out once. A repository's
/// first look is its `purge_looked_at` (migration 0049).
pub struct PostgresDirectoryPurge {
    pool: PgPool,
    statements: Statements,
}

impl PostgresDirectoryPurge {
    /// The purge of the deletions in `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }

    /// Claims one repository that is due. A hidden repository has no deletion time of its own: it
    /// is due with its organisation, or once its import is abandoned.
    async fn claim_repository(
        &self,
        due: DueBefore,
        now: i64,
        lease: i64,
    ) -> Result<Option<Claim>, DirectoryPurgeError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let found = self
            .statements
            .query_as::<(i64, String, String, bool, bool)>(
                "select r.id, r.organisation, r.name, r.deleted_with_organisation \
                     or (r.hidden and coalesce(o.deleted_at <= $1, false)), \
                     r.purge_looked_at is not null \
                 from repositories r join organisations o on o.name = r.organisation \
                 where (r.deleted_at <= $1 \
                         or (r.hidden and (o.deleted_at <= $1 or r.import_progressed_at <= $3))) \
                     and coalesce(r.purge_lease_expires_at, $2) <= $2 \
                     and coalesce(r.purge_looked_at, $4) <= $4 \
                 order by r.purge_lease_expires_at asc nulls first, \
                     coalesce(r.deleted_at, r.import_progressed_at), r.id \
                 limit 1",
            )
            .bind(due.deletion)
            .bind(now)
            .bind(due.import_progress)
            .bind(due.looked)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?;
        let Some((id, organisation, name, ends_undeletion, looked)) = found else {
            return Ok(None);
        };
        // The organisation's row is locked before the repository's, as its undeletion does.
        if ends_undeletion {
            self.statements
                .query(
                    "update organisations set \
                     purge_lease_expires_at = coalesce(purge_lease_expires_at, $2) \
                     where name = $1 and deleted_at is not null",
                )
                .bind(&organisation)
                .bind(now)
                .execute(&mut *transaction)
                .await
                .map_err(backend)?;
        }
        // Asked again: an undeletion, an import's progress or another claim may have committed
        // since the select.
        let claimed = self
            .statements
            .query_scalar::<i64>(
                "update repositories r set purge_lease_expires_at = $3, \
                     purge_claim = nextval('purge_claims') \
                 where r.id = $4 and coalesce(r.purge_lease_expires_at, $2) <= $2 \
                     and coalesce(r.purge_looked_at, $6) <= $6 \
                     and (r.deleted_at <= $1 or (r.hidden and (r.import_progressed_at <= $5 \
                         or exists (select 1 from organisations o \
                             where o.name = r.organisation and o.deleted_at <= $1)))) \
                 returning purge_claim",
            )
            .bind(due.deletion)
            .bind(now)
            .bind(now.saturating_add(lease))
            .bind(id)
            .bind(due.import_progress)
            .bind(due.looked)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?;
        let Some(claimed) = claimed else {
            return Ok(None);
        };
        transaction.commit().await.map_err(backend)?;
        Ok(Some(Claim {
            condemned: Condemned::Repository {
                repository: conversion::repository(id).map_err(backend)?,
                organisation: organisation.parse().map_err(backend)?,
                name: name.parse().map_err(backend)?,
                looked,
            },
            token: token(claimed)?,
        }))
    }

    /// Claims one deleted organisation that is due and holds no repository.
    async fn claim_organisation(
        &self,
        deleted_before: i64,
        now: i64,
        lease: i64,
    ) -> Result<Option<Claim>, DirectoryPurgeError> {
        let claimed = self
            .statements
            .query_as::<(String, i64)>(
                "update organisations set purge_lease_expires_at = $3, \
                     purge_claim = nextval('purge_claims') \
                 where name = (select o.name from organisations o \
                     where o.deleted_at <= $1 and coalesce(o.purge_lease_expires_at, $2) <= $2 \
                         and not exists (select 1 from repositories r \
                             where r.organisation = o.name) \
                     order by o.purge_lease_expires_at asc nulls first, o.deleted_at, o.name \
                     limit 1 for update skip locked) \
                 returning name, purge_claim",
            )
            .bind(deleted_before)
            .bind(now)
            .bind(now.saturating_add(lease))
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?;
        claimed
            .map(|(name, claimed)| {
                Ok(Claim {
                    condemned: Condemned::Organisation(name.parse().map_err(backend)?),
                    token: token(claimed)?,
                })
            })
            .transpose()
    }
}

fn token(stored: i64) -> Result<ClaimToken, DirectoryPurgeError> {
    u64::try_from(stored)
        .map(ClaimToken::new)
        .map_err(|_| backend(format!("a stored purge claim {stored} is negative")))
}

fn token_column(token: ClaimToken) -> Result<i64, DirectoryPurgeError> {
    conversion::number_column(token.value(), "purge claim").map_err(backend)
}

/// Holds the claimed repository's row as it is until the transaction ends, so that neither another
/// claim nor an undeletion comes between the check and what it allows.
const HOLD_REPOSITORY: &str = "select id from repositories \
     where id = $1 and purge_claim = $2 and (deleted_at is not null or hidden) for update";

fn backend(error: impl ToString) -> DirectoryPurgeError {
    DirectoryPurgeError::Backend(error.to_string())
}

#[async_trait::async_trait]
impl DirectoryPurge for PostgresDirectoryPurge {
    async fn claim(
        &self,
        due: DueBefore,
        now: i64,
        lease: i64,
    ) -> Result<Option<Claim>, DirectoryPurgeError> {
        match self.claim_repository(due, now, lease).await? {
            Some(condemned) => Ok(Some(condemned)),
            None => self.claim_organisation(due.deletion, now, lease).await,
        }
    }

    async fn renew(&self, claim: &Claim, lease: i64) -> Result<(), DirectoryPurgeError> {
        let renewal = match &claim.condemned {
            Condemned::Repository { repository, .. } => self
                .statements
                .query(
                    "update repositories set purge_lease_expires_at = \
                     floor(extract(epoch from now()))::bigint + $3 \
                     where id = $1 and purge_claim = $2 and (deleted_at is not null or hidden)",
                )
                .bind(conversion::repository_column(*repository).map_err(backend)?),
            Condemned::Organisation(organisation) => self
                .statements
                .query(
                    "update organisations set purge_lease_expires_at = \
                     floor(extract(epoch from now()))::bigint + $3 \
                     where name = $1 and purge_claim = $2 and deleted_at is not null",
                )
                .bind(organisation.as_str()),
        };
        let renewed = renewal
            .bind(token_column(claim.token)?)
            .bind(lease)
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        if renewed == 0 {
            return Err(DirectoryPurgeError::Lost);
        }
        Ok(())
    }

    async fn remove_rows(
        &self,
        repository: RepositoryId,
        token: ClaimToken,
    ) -> Result<u64, DirectoryPurgeError> {
        let id = conversion::repository_column(repository).map_err(backend)?;
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        self.statements
            .query_scalar::<i64>(HOLD_REPOSITORY)
            .bind(id)
            .bind(token_column(token)?)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?
            .ok_or(DirectoryPurgeError::Lost)?;
        for removal in REMOVALS {
            let removed = self
                .statements
                .query(removal)
                .bind(id)
                .execute(&mut *transaction)
                .await
                .map_err(backend)?
                .rows_affected();
            if removed > 0 {
                transaction.commit().await.map_err(backend)?;
                return Ok(removed);
            }
        }
        Ok(0)
    }

    async fn record_look(
        &self,
        repository: RepositoryId,
        token: ClaimToken,
        now: i64,
    ) -> Result<(), DirectoryPurgeError> {
        let recorded = self
            .statements
            .query(
                "update repositories set purge_looked_at = $3, purge_lease_expires_at = $3 \
                 where id = $1 and purge_claim = $2 and (deleted_at is not null or hidden)",
            )
            .bind(conversion::repository_column(repository).map_err(backend)?)
            .bind(token_column(token)?)
            .bind(now)
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        if recorded == 0 {
            return Err(DirectoryPurgeError::Lost);
        }
        Ok(())
    }

    async fn remove_repository(
        &self,
        repository: RepositoryId,
        token: ClaimToken,
    ) -> Result<(), DirectoryPurgeError> {
        let removed = self
            .statements
            .query(
                "delete from repositories \
                 where id = $1 and purge_claim = $2 and (deleted_at is not null or hidden)",
            )
            .bind(conversion::repository_column(repository).map_err(backend)?)
            .bind(token_column(token)?)
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        if removed == 0 {
            return Err(DirectoryPurgeError::Lost);
        }
        Ok(())
    }

    async fn remove_organisation(
        &self,
        organisation: &OrganisationName,
        token: ClaimToken,
    ) -> Result<(), DirectoryPurgeError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        self.statements
            .query_scalar::<String>(
                "select name from organisations \
                 where name = $1 and purge_claim = $2 and deleted_at is not null for update",
            )
            .bind(organisation.as_str())
            .bind(token_column(token)?)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?
            .ok_or(DirectoryPurgeError::Lost)?;
        // Grants go with their members, and teams with the organisation; its own row, last,
        // refuses while a repository refers to it.
        for removal in [
            "delete from members where organisation = $1",
            "delete from runner_registrations where organisation = $1",
            "delete from runner_pools where organisation = $1",
            "delete from organisations where name = $1",
        ] {
            self.statements
                .query(removal)
                .bind(organisation.as_str())
                .execute(&mut *transaction)
                .await
                .map_err(backend)?;
        }
        transaction.commit().await.map_err(backend)
    }
}
