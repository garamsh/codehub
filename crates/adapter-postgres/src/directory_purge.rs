use app::domain::name::OrganisationName;
use app::domain::repository::RepositoryId;
use app::port::driven::directory_purge::{
    Condemned, DirectoryPurge, DirectoryPurgeError, DueBefore,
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

/// A statement for each table holding a repository's rows, a table before those it refers to.
/// `draft_changes` goes with its drafts. The directory outbox stays: the deletion it holds may not
/// have been delivered yet.
const REMOVALS: [&str; 22] = [
    batch!("revert_reservations"),
    batch!("jobs"),
    batch!("runs"),
    batch!("runner_registrations"),
    batch!("grants"),
    batch!("team_grants"),
    batch!("public_repositories"),
    batch!("cache_refs"),
    batch!("workspace_cache_refs"),
    batch!("drafts"),
    batch!("folder_refs"),
    batch!("release_refs"),
    batch!("owed_checks"),
    batch!("refs"),
    batch!("tree_roots"),
    batch!("trees"),
    batch!("file_version_entries"),
    batch!("file_version_sets"),
    batch!("file_version_nodes"),
    batch!("blames"),
    batch!("changeset_skips"),
    batch!("changesets"),
];

/// The purge in PostgreSQL. A claim is the `purge_lease_expires_at` of a repository or an
/// organisation, which the directory's undeletion refuses once it is set.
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
    ) -> Result<Option<Condemned>, DirectoryPurgeError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let found = self
            .statements
            .query_as::<(i64, String, String, bool)>(
                "select r.id, r.organisation, r.name, r.deleted_with_organisation \
                     or (r.hidden and coalesce(o.deleted_at <= $1, false)) \
                 from repositories r join organisations o on o.name = r.organisation \
                 where (r.deleted_at <= $1 \
                         or (r.hidden and (o.deleted_at <= $1 or r.import_progressed_at <= $3))) \
                     and coalesce(r.purge_lease_expires_at, $2) <= $2 \
                 order by r.purge_lease_expires_at asc nulls first, \
                     coalesce(r.deleted_at, r.import_progressed_at), r.id \
                 limit 1",
            )
            .bind(due.deletion)
            .bind(now)
            .bind(due.import_progress)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?;
        let Some((id, organisation, name, ends_undeletion)) = found else {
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
            .query(
                "update repositories r set purge_lease_expires_at = $3 \
                 where r.id = $4 and coalesce(r.purge_lease_expires_at, $2) <= $2 \
                     and (r.deleted_at <= $1 or (r.hidden and (r.import_progressed_at <= $5 \
                         or exists (select 1 from organisations o \
                             where o.name = r.organisation and o.deleted_at <= $1))))",
            )
            .bind(due.deletion)
            .bind(now)
            .bind(now.saturating_add(lease))
            .bind(id)
            .bind(due.import_progress)
            .execute(&mut *transaction)
            .await
            .map_err(backend)?
            .rows_affected();
        if claimed == 0 {
            return Ok(None);
        }
        transaction.commit().await.map_err(backend)?;
        Ok(Some(Condemned::Repository {
            repository: conversion::repository(id).map_err(backend)?,
            organisation: organisation.parse().map_err(backend)?,
            name: name.parse().map_err(backend)?,
        }))
    }

    /// Claims one deleted organisation that is due and holds no repository.
    async fn claim_organisation(
        &self,
        deleted_before: i64,
        now: i64,
        lease: i64,
    ) -> Result<Option<Condemned>, DirectoryPurgeError> {
        let claimed = self
            .statements
            .query_scalar::<String>(
                "update organisations set purge_lease_expires_at = $3 \
                 where name = (select o.name from organisations o \
                     where o.deleted_at <= $1 and coalesce(o.purge_lease_expires_at, $2) <= $2 \
                         and not exists (select 1 from repositories r \
                             where r.organisation = o.name) \
                     order by o.purge_lease_expires_at asc nulls first, o.deleted_at, o.name \
                     limit 1 for update skip locked) \
                 returning name",
            )
            .bind(deleted_before)
            .bind(now)
            .bind(now.saturating_add(lease))
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?;
        claimed
            .map(|name| Ok(Condemned::Organisation(name.parse().map_err(backend)?)))
            .transpose()
    }
}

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
    ) -> Result<Option<Condemned>, DirectoryPurgeError> {
        match self.claim_repository(due, now, lease).await? {
            Some(condemned) => Ok(Some(condemned)),
            None => self.claim_organisation(due.deletion, now, lease).await,
        }
    }

    async fn renew(&self, condemned: &Condemned, until: i64) -> Result<(), DirectoryPurgeError> {
        let renewal = match condemned {
            Condemned::Repository { repository, .. } => self
                .statements
                .query(
                    "update repositories set purge_lease_expires_at = $2 \
                     where id = $1 and purge_lease_expires_at is not null",
                )
                .bind(conversion::repository_column(*repository).map_err(backend)?),
            Condemned::Organisation(organisation) => self
                .statements
                .query(
                    "update organisations set purge_lease_expires_at = $2 \
                     where name = $1 and purge_lease_expires_at is not null",
                )
                .bind(organisation.as_str()),
        };
        let renewed = renewal
            .bind(until)
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        if renewed == 0 {
            return Err(DirectoryPurgeError::Gone);
        }
        Ok(())
    }

    async fn remove_rows(&self, repository: RepositoryId) -> Result<u64, DirectoryPurgeError> {
        let id = conversion::repository_column(repository).map_err(backend)?;
        for removal in REMOVALS {
            let removed = self
                .statements
                .query(removal)
                .bind(id)
                .execute(&self.pool)
                .await
                .map_err(backend)?
                .rows_affected();
            if removed > 0 {
                return Ok(removed);
            }
        }
        Ok(0)
    }

    async fn remove_repository(&self, repository: RepositoryId) -> Result<(), DirectoryPurgeError> {
        self.statements
            .query(
                "delete from repositories where id = $1 and (deleted_at is not null \
                     or (hidden and purge_lease_expires_at is not null))",
            )
            .bind(conversion::repository_column(repository).map_err(backend)?)
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn remove_organisation(
        &self,
        organisation: &OrganisationName,
    ) -> Result<(), DirectoryPurgeError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        // Grants go with their members, and teams with the organisation; its own row, last, refuses while a
        // repository refers to it.
        for removal in [
            "delete from members where organisation = $1 and exists \
                 (select 1 from organisations where name = $1 and deleted_at is not null)",
            "delete from runner_registrations where organisation = $1 and exists \
                 (select 1 from organisations where name = $1 and deleted_at is not null)",
            "delete from organisations where name = $1 and deleted_at is not null",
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
