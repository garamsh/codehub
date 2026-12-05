use app::domain::deletion::Deletion;
use app::domain::name::{OrganisationName, RepositoryName};
use app::domain::repository::RepositoryId;
use app::port::driven::repository_directory::{DirectoryError, RepositoryDirectory};
use sqlx::{PgConnection, PgPool};

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The repository directory in PostgreSQL; it numbers repositories from 1 in creation order,
/// leaving gaps where a creation lost to an existing name. It writes each change as an outbox
/// entry in the transaction that makes it, and a deletion cancels the unfinished jobs and runs in
/// that same transaction.
///
/// Whatever adds or restores a repository holds a share lock on its organisation's row, which the
/// organisation's deletion conflicts with, so no repository is left live in a deleted
/// organisation.
pub struct PostgresRepositoryDirectory {
    pool: PgPool,
    statements: Statements,
}

impl PostgresRepositoryDirectory {
    /// A repository directory over `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }
}

fn backend(error: impl ToString) -> DirectoryError {
    DirectoryError::Backend(error.to_string())
}

fn identifier(value: i64) -> Result<RepositoryId, DirectoryError> {
    u64::try_from(value).map(RepositoryId::new).map_err(|_| {
        backend(format!(
            "a stored repository identifier {value} is negative"
        ))
    })
}

/// What an organisation's row says: absent, live, or deleted at a time.
#[derive(Clone, Copy)]
enum Organisation {
    Absent,
    Live,
    Deleted(i64),
}

impl PostgresRepositoryDirectory {
    /// The organisation `name`, its row share-locked until the transaction ends.
    async fn share_organisation(
        &self,
        transaction: &mut PgConnection,
        name: &OrganisationName,
    ) -> Result<Organisation, DirectoryError> {
        let found = self
            .statements
            .query_scalar::<Option<i64>>(
                "select deleted_at from organisations where name = $1 for share",
            )
            .bind(name.as_str())
            .fetch_optional(transaction)
            .await
            .map_err(backend)?;
        Ok(match found {
            None => Organisation::Absent,
            Some(None) => Organisation::Live,
            Some(Some(deleted_at)) => Organisation::Deleted(deleted_at),
        })
    }

    /// Cancels the unfinished jobs and runs of `repositories`. A run being reported cannot be
    /// cancelled and ends at its deadline.
    async fn cancel_work(
        &self,
        transaction: &mut PgConnection,
        repositories: &[i64],
    ) -> Result<(), DirectoryError> {
        self.statements
            .query(
                "update jobs set state = 'cancelled', lease_expires_at = null, deadline = null, \
                 updated_at = now() \
                 where repository = any($1) and state in ('waiting', 'queued', 'running')",
            )
            .bind(repositories)
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        self.statements
            .query(
                "update runs set state = 'cancelled', lease_expires_at = null, deadline = null, \
                 updated_at = now() \
                 where repository = any($1) and state in ('queued', 'running')",
            )
            .bind(repositories)
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl RepositoryDirectory for PostgresRepositoryDirectory {
    async fn create_organisation(&self, name: &OrganisationName) -> Result<(), DirectoryError> {
        let created = self
            .statements
            .query("insert into organisations (name) values ($1) on conflict (name) do nothing")
            .bind(name.as_str())
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        if created == 0 {
            let deleted_at = self
                .statements
                .query_scalar::<Option<i64>>("select deleted_at from organisations where name = $1")
                .bind(name.as_str())
                .fetch_optional(&self.pool)
                .await
                .map_err(backend)?
                .flatten();
            return Err(match deleted_at {
                Some(deleted_at) => DirectoryError::OrganisationDeleted {
                    organisation: name.clone(),
                    deleted_at,
                },
                None => DirectoryError::OrganisationExists(name.clone()),
            });
        }
        Ok(())
    }

    async fn create_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        match self
            .share_organisation(&mut transaction, organisation)
            .await?
        {
            Organisation::Live => {}
            Organisation::Absent => {
                return Err(DirectoryError::OrganisationNotFound(organisation.clone()));
            }
            Organisation::Deleted(deleted_at) => {
                return Err(DirectoryError::OrganisationDeleted {
                    organisation: organisation.clone(),
                    deleted_at,
                });
            }
        }
        let inserted = self
            .statements
            .query_as::<(i64, i64)>(
                "insert into repositories (organisation, name) values ($1, $2) \
             on conflict (organisation, name) do nothing returning id, change_sequence",
            )
            .bind(organisation.as_str())
            .bind(repository.as_str())
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?;
        let Some((id, sequence)) = inserted else {
            let deleted_at = self
                .statements
                .query_scalar::<Option<i64>>(
                    "select deleted_at from repositories where organisation = $1 and name = $2",
                )
                .bind(organisation.as_str())
                .bind(repository.as_str())
                .fetch_optional(&mut *transaction)
                .await
                .map_err(backend)?
                .flatten();
            return Err(match deleted_at {
                Some(deleted_at) => DirectoryError::RepositoryDeleted {
                    organisation: organisation.clone(),
                    repository: repository.clone(),
                    deleted_at,
                },
                None => DirectoryError::RepositoryExists(organisation.clone(), repository.clone()),
            });
        };
        self.statements
            .query(
                "insert into directory_outbox (repository, organisation, name, kind, sequence) \
             values ($1, $2, $3, 'created', $4)",
            )
            .bind(id)
            .bind(organisation.as_str())
            .bind(repository.as_str())
            .bind(sequence)
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        transaction.commit().await.map_err(backend)?;
        identifier(id)
    }

    async fn find_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError> {
        let found = self
            .statements
            .query_scalar::<i64>(
                "select id from repositories \
                 where organisation = $1 and name = $2 and deleted_at is null",
            )
            .bind(organisation.as_str())
            .bind(repository.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?;
        match found {
            Some(id) => identifier(id),
            None => Err(DirectoryError::RepositoryNotFound(
                organisation.clone(),
                repository.clone(),
            )),
        }
    }

    async fn names_of(
        &self,
        repository: RepositoryId,
    ) -> Result<Option<(OrganisationName, RepositoryName)>, DirectoryError> {
        // An identifier outside the stored range was never assigned.
        let Ok(id) = conversion::repository_column(repository) else {
            return Ok(None);
        };
        let found = self
            .statements
            .query_as::<(String, String)>(
                "select organisation, name from repositories \
                 where id = $1 and deleted_at is null",
            )
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?;
        found
            .map(|(organisation, name)| {
                Ok((
                    organisation.parse().map_err(backend)?,
                    name.parse().map_err(backend)?,
                ))
            })
            .transpose()
    }

    async fn find_deleted_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError> {
        let found = self
            .statements
            .query_scalar::<i64>(
                "select r.id from repositories r \
                 join organisations o on o.name = r.organisation and o.deleted_at is null \
                 where r.organisation = $1 and r.name = $2 and r.deleted_at is not null",
            )
            .bind(organisation.as_str())
            .bind(repository.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?;
        match found {
            Some(id) => identifier(id),
            None => Err(DirectoryError::RepositoryNotFound(
                organisation.clone(),
                repository.clone(),
            )),
        }
    }

    async fn delete_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        deletion: &Deletion,
    ) -> Result<RepositoryId, DirectoryError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let deleted = self
            .statements
            .query_scalar::<i64>(
                "with gone as ( \
                     update repositories set deleted_at = $3, deleted_by_issuer = $4, \
                         deleted_by_subject = $5, change_sequence = change_sequence + 1 \
                     where organisation = $1 and name = $2 and deleted_at is null \
                     returning id, organisation, name, change_sequence) \
                 insert into directory_outbox (repository, organisation, name, kind, sequence) \
                 select id, organisation, name, 'deleted', change_sequence from gone \
                 returning repository",
            )
            .bind(organisation.as_str())
            .bind(repository.as_str())
            .bind(deletion.at)
            .bind(deletion.by.issuer())
            .bind(deletion.by.subject())
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?;
        let Some(id) = deleted else {
            return Err(DirectoryError::RepositoryNotFound(
                organisation.clone(),
                repository.clone(),
            ));
        };
        self.cancel_work(&mut transaction, &[id]).await?;
        transaction.commit().await.map_err(backend)?;
        identifier(id)
    }

    async fn undelete_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError> {
        let not_found =
            || DirectoryError::RepositoryNotFound(organisation.clone(), repository.clone());
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let Organisation::Live = self
            .share_organisation(&mut transaction, organisation)
            .await?
        else {
            return Err(not_found());
        };
        let restored = self
            .statements
            .query_scalar::<i64>(
                "with back as ( \
                     update repositories set deleted_at = null, deleted_by_issuer = null, \
                         deleted_by_subject = null, deleted_with_organisation = false, \
                         change_sequence = change_sequence + 1 \
                     where organisation = $1 and name = $2 and deleted_at is not null \
                     returning id, organisation, name, change_sequence) \
                 insert into directory_outbox (repository, organisation, name, kind, sequence) \
                 select id, organisation, name, 'created', change_sequence from back \
                 returning repository",
            )
            .bind(organisation.as_str())
            .bind(repository.as_str())
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?
            .ok_or_else(not_found)?;
        transaction.commit().await.map_err(backend)?;
        identifier(restored)
    }

    async fn delete_organisation(
        &self,
        name: &OrganisationName,
        deletion: &Deletion,
    ) -> Result<Vec<RepositoryId>, DirectoryError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let marked = self
            .statements
            .query(
                "update organisations set deleted_at = $2, deleted_by_issuer = $3, \
                 deleted_by_subject = $4 where name = $1 and deleted_at is null",
            )
            .bind(name.as_str())
            .bind(deletion.at)
            .bind(deletion.by.issuer())
            .bind(deletion.by.subject())
            .execute(&mut *transaction)
            .await
            .map_err(backend)?
            .rows_affected();
        if marked == 0 {
            return Err(DirectoryError::OrganisationNotFound(name.clone()));
        }
        let mut deleted = self
            .statements
            .query_scalar::<i64>(
                "with gone as ( \
                     update repositories set deleted_at = $2, deleted_by_issuer = $3, \
                         deleted_by_subject = $4, deleted_with_organisation = true, \
                         change_sequence = change_sequence + 1 \
                     where organisation = $1 and deleted_at is null \
                     returning id, organisation, name, change_sequence) \
                 insert into directory_outbox (repository, organisation, name, kind, sequence) \
                 select id, organisation, name, 'deleted', change_sequence from gone order by id \
                 returning repository",
            )
            .bind(name.as_str())
            .bind(deletion.at)
            .bind(deletion.by.issuer())
            .bind(deletion.by.subject())
            .fetch_all(&mut *transaction)
            .await
            .map_err(backend)?;
        deleted.sort_unstable();
        self.cancel_work(&mut transaction, &deleted).await?;
        transaction.commit().await.map_err(backend)?;
        deleted.into_iter().map(identifier).collect()
    }

    async fn undelete_organisation(
        &self,
        name: &OrganisationName,
    ) -> Result<Vec<RepositoryId>, DirectoryError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let cleared = self
            .statements
            .query(
                "update organisations set deleted_at = null, deleted_by_issuer = null, \
                 deleted_by_subject = null where name = $1 and deleted_at is not null",
            )
            .bind(name.as_str())
            .execute(&mut *transaction)
            .await
            .map_err(backend)?
            .rows_affected();
        if cleared == 0 {
            return Err(DirectoryError::OrganisationNotFound(name.clone()));
        }
        let mut restored = self
            .statements
            .query_scalar::<i64>(
                "with back as ( \
                     update repositories set deleted_at = null, deleted_by_issuer = null, \
                         deleted_by_subject = null, deleted_with_organisation = false, \
                         change_sequence = change_sequence + 1 \
                     where organisation = $1 and deleted_with_organisation \
                     returning id, organisation, name, change_sequence) \
                 insert into directory_outbox (repository, organisation, name, kind, sequence) \
                 select id, organisation, name, 'created', change_sequence from back order by id \
                 returning repository",
            )
            .bind(name.as_str())
            .fetch_all(&mut *transaction)
            .await
            .map_err(backend)?;
        restored.sort_unstable();
        transaction.commit().await.map_err(backend)?;
        restored.into_iter().map(identifier).collect()
    }
}
