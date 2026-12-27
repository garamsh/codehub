use app::domain::organisation::deletion::Deletion;
use app::domain::organisation::description::Description;
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::organisation::principal::ChangedBy;
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::organisation::repository_directory::{
    DirectoryError, RepositoryDirectory, RepositoryEntry,
};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

use crate::checks::job_rows::now_seconds;
use crate::conversion;
use crate::database::Database;
use crate::organisation::permission_history::{self, Subject};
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

impl PostgresRepositoryDirectory {
    /// Inserts the repository's row in a live organisation and returns its identifier and change
    /// sequence.
    async fn insert(
        &self,
        transaction: &mut Transaction<'_, Postgres>,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        description: &Description,
        hidden: bool,
    ) -> Result<(i64, i64), DirectoryError> {
        self.require_live(transaction, organisation).await?;
        let inserted = self
            .statements
            .query_as::<(i64, i64)>(
                "insert into repositories (organisation, name, description, hidden) \
             values ($1, $2, $3, $4) \
             on conflict (organisation, name) do nothing returning id, change_sequence",
            )
            .bind(organisation.as_str())
            .bind(repository.as_str())
            .bind(description.as_str())
            .bind(hidden)
            .fetch_optional(&mut **transaction)
            .await
            .map_err(backend)?;
        if let Some(inserted) = inserted {
            return Ok(inserted);
        }
        let deleted_at = self
            .statements
            .query_scalar::<Option<i64>>(
                "select deleted_at from repositories where organisation = $1 and name = $2",
            )
            .bind(organisation.as_str())
            .bind(repository.as_str())
            .fetch_optional(&mut **transaction)
            .await
            .map_err(backend)?
            .flatten();
        Err(match deleted_at {
            Some(deleted_at) => DirectoryError::RepositoryDeleted {
                organisation: organisation.clone(),
                repository: repository.clone(),
                deleted_at,
            },
            None => DirectoryError::RepositoryExists(organisation.clone(), repository.clone()),
        })
    }

    /// Writes the outbox entry of the repository's creation.
    async fn announce(
        &self,
        transaction: &mut Transaction<'_, Postgres>,
        id: i64,
        organisation: &str,
        name: &str,
        sequence: i64,
    ) -> Result<(), DirectoryError> {
        self.statements
            .query(
                "insert into directory_outbox (repository, organisation, name, kind, sequence) \
             values ($1, $2, $3, 'created', $4)",
            )
            .bind(id)
            .bind(organisation)
            .bind(name)
            .bind(sequence)
            .execute(&mut **transaction)
            .await
            .map_err(backend)?;
        Ok(())
    }
}

fn backend(error: impl ToString) -> DirectoryError {
    DirectoryError::Backend(error.to_string())
}

/// The entry of a repository read back as its name, its identifier and its description.
fn entry(
    (name, id, description): (String, i64, String),
) -> Result<RepositoryEntry, DirectoryError> {
    Ok(RepositoryEntry {
        name: name.parse().map_err(backend)?,
        id: identifier(id)?,
        description: description.parse().map_err(backend)?,
    })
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

    /// Share-locks the organisation `name` and refuses one that is absent or deleted.
    async fn require_live(
        &self,
        transaction: &mut PgConnection,
        name: &OrganisationName,
    ) -> Result<(), DirectoryError> {
        match self.share_organisation(transaction, name).await? {
            Organisation::Live => Ok(()),
            Organisation::Absent => Err(DirectoryError::OrganisationNotFound(name.clone())),
            Organisation::Deleted(deleted_at) => Err(DirectoryError::OrganisationDeleted {
                organisation: name.clone(),
                deleted_at,
            }),
        }
    }

    /// Begins a deletion or its undoing in `organisation` by `by`, refused where `by` may no longer
    /// make it. Whether the organisation is there, each statement that marks it or what it holds
    /// asks itself.
    async fn begin(
        &self,
        organisation: &OrganisationName,
        by: &ChangedBy,
    ) -> Result<Transaction<'static, Postgres>, DirectoryError> {
        let mut transaction = permission_history::begin(&self.pool, self.statements, organisation)
            .await
            .map_err(backend)?;
        let grounds =
            permission_history::grounds(self.statements, &mut transaction, organisation, by)
                .await
                .map_err(backend)?;
        if grounds.allowed {
            Ok(transaction)
        } else {
            Err(DirectoryError::NotAnAdministrator)
        }
    }

    /// Records a change of `organisation`'s permissions (ADR 0117).
    async fn record(
        &self,
        transaction: &mut PgConnection,
        organisation: &OrganisationName,
        by: &ChangedBy,
        subject: Subject<'_>,
        given: bool,
    ) -> Result<(), DirectoryError> {
        permission_history::record(
            self.statements,
            transaction,
            organisation,
            by,
            subject,
            given,
        )
        .await
        .map_err(backend)
    }

    /// Cancels the unfinished jobs and runs of `repositories`. A run being reported cannot be
    /// cancelled and ends at its deadline.
    async fn cancel_work(
        &self,
        transaction: &mut PgConnection,
        repositories: &[i64],
    ) -> Result<(), DirectoryError> {
        self.statements
            .query(concat!(
                "update jobs set state = 'cancelled', lease_expires_at = null, deadline = null, \
                 updated_at = now(), ended_at = ",
                now_seconds!(),
                " where repository = any($1) and state in ('waiting', 'queued', 'running')"
            ))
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
    async fn create_organisation(
        &self,
        name: &OrganisationName,
        by: &ChangedBy,
    ) -> Result<(), DirectoryError> {
        let mut transaction = permission_history::begin(&self.pool, self.statements, name)
            .await
            .map_err(backend)?;
        let created = self
            .statements
            .query("insert into organisations (name) values ($1) on conflict (name) do nothing")
            .bind(name.as_str())
            .execute(&mut *transaction)
            .await
            .map_err(backend)?
            .rows_affected();
        if created == 0 {
            return Err(
                match self.share_organisation(&mut transaction, name).await? {
                    Organisation::Deleted(deleted_at) => DirectoryError::OrganisationDeleted {
                        organisation: name.clone(),
                        deleted_at,
                    },
                    Organisation::Absent | Organisation::Live => {
                        DirectoryError::OrganisationExists(name.clone())
                    }
                },
            );
        }
        self.record(&mut transaction, name, by, Subject::NewOrganisation, true)
            .await?;
        transaction.commit().await.map_err(backend)
    }

    async fn create_described_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        description: &Description,
    ) -> Result<RepositoryId, DirectoryError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let (id, sequence) = self
            .insert(
                &mut transaction,
                organisation,
                repository,
                description,
                false,
            )
            .await?;
        self.announce(
            &mut transaction,
            id,
            organisation.as_str(),
            repository.as_str(),
            sequence,
        )
        .await?;
        transaction.commit().await.map_err(backend)?;
        identifier(id)
    }

    async fn describe_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        description: &Description,
    ) -> Result<RepositoryId, DirectoryError> {
        let described = self
            .statements
            .query_scalar::<i64>(
                "update repositories set description = $3 \
                 where organisation = $1 and name = $2 and deleted_at is null and not hidden \
                 returning id",
            )
            .bind(organisation.as_str())
            .bind(repository.as_str())
            .bind(description.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?;
        match described {
            Some(id) => identifier(id),
            None => Err(DirectoryError::RepositoryNotFound(
                organisation.clone(),
                repository.clone(),
            )),
        }
    }

    async fn create_hidden_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let (id, _) = self
            .insert(
                &mut transaction,
                organisation,
                repository,
                &Description::default(),
                true,
            )
            .await?;
        transaction.commit().await.map_err(backend)?;
        identifier(id)
    }

    async fn record_import_progress(&self, repository: RepositoryId) -> Result<(), DirectoryError> {
        let recorded = self
            .statements
            .query(
                "update repositories set \
                 import_progressed_at = extract(epoch from clock_timestamp())::bigint \
                 where id = $1 and hidden and purge_lease_expires_at is null",
            )
            .bind(conversion::repository_column(repository).map_err(backend)?)
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        if recorded == 0 {
            return Err(backend(format!("repository {repository} takes no import")));
        }
        Ok(())
    }

    async fn reveal_repository(&self, repository: RepositoryId) -> Result<(), DirectoryError> {
        let id = conversion::repository_column(repository).map_err(backend)?;
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let hidden_in = self
            .statements
            .query_scalar::<String>(
                "select organisation from repositories where id = $1 and hidden",
            )
            .bind(id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?;
        if let Some(organisation) = &hidden_in {
            let organisation = organisation.parse().map_err(backend)?;
            self.require_live(&mut transaction, &organisation).await?;
        }
        let revealed = self
            .statements
            .query_as::<(String, String, i64)>(
                "update repositories set hidden = false where id = $1 and hidden \
             and purge_lease_expires_at is null \
             returning organisation, name, change_sequence",
            )
            .bind(id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?;
        match revealed {
            Some((organisation, name, sequence)) => {
                self.announce(&mut transaction, id, &organisation, &name, sequence)
                    .await?;
                transaction.commit().await.map_err(backend)
            }
            None if hidden_in.is_some() => Err(backend(format!(
                "repository {repository} was not revealed: it is being purged"
            ))),
            None => match self.names_of(repository).await? {
                Some(_) => Ok(()),
                None => Err(backend(format!(
                    "no repository has the identifier {repository}"
                ))),
            },
        }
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
                 where organisation = $1 and name = $2 and deleted_at is null and not hidden",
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

    async fn repositories_of(
        &self,
        organisation: &OrganisationName,
    ) -> Result<Vec<(RepositoryName, RepositoryId)>, DirectoryError> {
        let found = self
            .statements
            .query_as::<(String, i64)>(
                "select name, id from repositories \
                 where organisation = $1 and deleted_at is null and not hidden order by name",
            )
            .bind(organisation.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        found
            .into_iter()
            .map(|(name, id)| Ok((name.parse().map_err(backend)?, identifier(id)?)))
            .collect()
    }

    async fn repository_entry(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryEntry, DirectoryError> {
        let found = self
            .statements
            .query_as::<(String, i64, String)>(
                "select name, id, description from repositories \
                 where organisation = $1 and name = $2 and deleted_at is null and not hidden",
            )
            .bind(organisation.as_str())
            .bind(repository.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?;
        match found {
            Some(found) => entry(found),
            None => Err(DirectoryError::RepositoryNotFound(
                organisation.clone(),
                repository.clone(),
            )),
        }
    }

    async fn repository_entries(
        &self,
        organisation: &OrganisationName,
        after: Option<&RepositoryName>,
        count: usize,
    ) -> Result<Vec<RepositoryEntry>, DirectoryError> {
        let count = i64::try_from(count).map_err(backend)?;
        let found = self
            .statements
            .query_as::<(String, i64, String)>(
                "select name, id, description from repositories \
                 where organisation = $1 and deleted_at is null and not hidden \
                 and ($2::text is null or name > $2 collate \"C\") \
                 order by name collate \"C\" limit $3",
            )
            .bind(organisation.as_str())
            .bind(after.map(RepositoryName::as_str))
            .bind(count)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        found.into_iter().map(entry).collect()
    }

    async fn organisations(
        &self,
        after: Option<&OrganisationName>,
        count: usize,
    ) -> Result<Vec<OrganisationName>, DirectoryError> {
        let count = i64::try_from(count).map_err(backend)?;
        let found = self
            .statements
            .query_scalar::<String>(
                "select name from organisations where deleted_at is null \
                 and ($1::text is null or name > $1 collate \"C\") \
                 order by name collate \"C\" limit $2",
            )
            .bind(after.map(OrganisationName::as_str))
            .bind(count)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        found
            .into_iter()
            .map(|name| name.parse().map_err(backend))
            .collect()
    }

    async fn live_organisations(
        &self,
        names: &[OrganisationName],
    ) -> Result<Vec<OrganisationName>, DirectoryError> {
        let texts: Vec<&str> = names.iter().map(OrganisationName::as_str).collect();
        let live = self
            .statements
            .query_scalar::<String>(
                "select name from organisations where name = any($1) and deleted_at is null",
            )
            .bind(&texts)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        Ok(names
            .iter()
            .filter(|name| live.iter().any(|live| live == name.as_str()))
            .cloned()
            .collect())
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
                 where r.organisation = $1 and r.name = $2 and r.deleted_at is not null \
                     and r.purge_lease_expires_at is null",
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
        let (actor_issuer, actor_subject) = conversion::actor_columns(deletion.by.actor.as_ref());
        let mut transaction = self.begin(organisation, &deletion.by).await?;
        let deleted = self
            .statements
            .query_scalar::<i64>(
                "with gone as ( \
                     update repositories set deleted_at = $3, deleted_by = $4::uuid, \
                         deleted_by_actor_issuer = $5, deleted_by_actor_subject = $6, \
                         change_sequence = change_sequence + 1 \
                     where organisation = $1 and name = $2 and deleted_at is null \
                         and not hidden \
                     returning id, organisation, name, change_sequence) \
                 insert into directory_outbox (repository, organisation, name, kind, sequence) \
                 select id, organisation, name, 'deleted', change_sequence from gone \
                 returning repository",
            )
            .bind(organisation.as_str())
            .bind(repository.as_str())
            .bind(deletion.at)
            .bind(conversion::principal_column(deletion.by.principal))
            .bind(actor_issuer)
            .bind(actor_subject)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?;
        let Some(id) = deleted else {
            return Err(DirectoryError::RepositoryNotFound(
                organisation.clone(),
                repository.clone(),
            ));
        };
        self.record(
            &mut transaction,
            organisation,
            &deletion.by,
            Subject::Repository(id),
            false,
        )
        .await?;
        self.cancel_work(&mut transaction, &[id]).await?;
        transaction.commit().await.map_err(backend)?;
        identifier(id)
    }

    async fn undelete_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        by: &ChangedBy,
    ) -> Result<RepositoryId, DirectoryError> {
        let not_found =
            || DirectoryError::RepositoryNotFound(organisation.clone(), repository.clone());
        let mut transaction = self.begin(organisation, by).await?;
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
                     update repositories set deleted_at = null, deleted_by = null, \
                         deleted_by_actor_issuer = null, deleted_by_actor_subject = null, \
                         deleted_with_organisation = false, \
                         change_sequence = change_sequence + 1 \
                     where organisation = $1 and name = $2 and deleted_at is not null \
                         and purge_lease_expires_at is null \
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
        self.record(
            &mut transaction,
            organisation,
            by,
            Subject::Repository(restored),
            true,
        )
        .await?;
        transaction.commit().await.map_err(backend)?;
        identifier(restored)
    }

    async fn delete_organisation(
        &self,
        name: &OrganisationName,
        deletion: &Deletion,
    ) -> Result<Vec<RepositoryId>, DirectoryError> {
        let (actor_issuer, actor_subject) = conversion::actor_columns(deletion.by.actor.as_ref());
        let mut transaction = self.begin(name, &deletion.by).await?;
        let marked = self
            .statements
            .query(
                "update organisations set deleted_at = $2, deleted_by = $3::uuid, \
                 deleted_by_actor_issuer = $4, deleted_by_actor_subject = $5 \
                 where name = $1 and deleted_at is null",
            )
            .bind(name.as_str())
            .bind(deletion.at)
            .bind(conversion::principal_column(deletion.by.principal))
            .bind(actor_issuer)
            .bind(actor_subject)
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
                     update repositories set deleted_at = $2, deleted_by = $3::uuid, \
                         deleted_by_actor_issuer = $4, deleted_by_actor_subject = $5, \
                         deleted_with_organisation = true, \
                         change_sequence = change_sequence + 1 \
                     where organisation = $1 and deleted_at is null and not hidden \
                     returning id, organisation, name, change_sequence) \
                 insert into directory_outbox (repository, organisation, name, kind, sequence) \
                 select id, organisation, name, 'deleted', change_sequence from gone order by id \
                 returning repository",
            )
            .bind(name.as_str())
            .bind(deletion.at)
            .bind(conversion::principal_column(deletion.by.principal))
            .bind(actor_issuer)
            .bind(actor_subject)
            .fetch_all(&mut *transaction)
            .await
            .map_err(backend)?;
        deleted.sort_unstable();
        self.record(
            &mut transaction,
            name,
            &deletion.by,
            Subject::Organisation,
            false,
        )
        .await?;
        self.cancel_work(&mut transaction, &deleted).await?;
        transaction.commit().await.map_err(backend)?;
        deleted.into_iter().map(identifier).collect()
    }

    async fn undelete_organisation(
        &self,
        name: &OrganisationName,
        by: &ChangedBy,
    ) -> Result<Vec<RepositoryId>, DirectoryError> {
        let mut transaction = self.begin(name, by).await?;
        let cleared = self
            .statements
            .query(
                "update organisations set deleted_at = null, deleted_by = null, \
                 deleted_by_actor_issuer = null, deleted_by_actor_subject = null \
                 where name = $1 and deleted_at is not null \
                 and purge_lease_expires_at is null",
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
                     update repositories set deleted_at = null, deleted_by = null, \
                         deleted_by_actor_issuer = null, deleted_by_actor_subject = null, \
                         deleted_with_organisation = false, \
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
        self.record(&mut transaction, name, by, Subject::Organisation, true)
            .await?;
        transaction.commit().await.map_err(backend)?;
        restored.into_iter().map(identifier).collect()
    }
}
