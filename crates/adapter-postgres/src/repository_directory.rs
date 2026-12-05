use app::domain::name::{OrganisationName, RepositoryName};
use app::domain::repository::RepositoryId;
use app::port::driven::repository_directory::{DirectoryError, RepositoryDirectory};
use sqlx::{PgPool, Postgres, Transaction};

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The repository directory in PostgreSQL; it numbers repositories from 1 in creation order,
/// leaving gaps where a creation lost to an existing name. It writes each creation as an outbox
/// entry in the transaction that inserts the repository.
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
    /// Inserts the repository's row and returns its identifier and change sequence.
    async fn insert(
        &self,
        transaction: &mut Transaction<'_, Postgres>,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        hidden: bool,
    ) -> Result<(i64, i64), DirectoryError> {
        let inserted = self
            .statements
            .query_as::<(i64, i64)>(
                "insert into repositories (organisation, name, hidden) values ($1, $2, $3) \
             on conflict (organisation, name) do nothing returning id, change_sequence",
            )
            .bind(organisation.as_str())
            .bind(repository.as_str())
            .bind(hidden)
            .fetch_optional(&mut **transaction)
            .await
            .map_err(|error| {
                let no_organisation = error
                    .as_database_error()
                    .is_some_and(|error| error.is_foreign_key_violation());
                if no_organisation {
                    DirectoryError::OrganisationNotFound(organisation.clone())
                } else {
                    backend(error)
                }
            })?;
        inserted.ok_or_else(|| {
            DirectoryError::RepositoryExists(organisation.clone(), repository.clone())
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

fn identifier(value: i64) -> Result<RepositoryId, DirectoryError> {
    u64::try_from(value).map(RepositoryId::new).map_err(|_| {
        backend(format!(
            "a stored repository identifier {value} is negative"
        ))
    })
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
            return Err(DirectoryError::OrganisationExists(name.clone()));
        }
        Ok(())
    }

    async fn create_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let (id, sequence) = self
            .insert(&mut transaction, organisation, repository, false)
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

    async fn create_hidden_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let (id, _) = self
            .insert(&mut transaction, organisation, repository, true)
            .await?;
        transaction.commit().await.map_err(backend)?;
        identifier(id)
    }

    async fn reveal_repository(&self, repository: RepositoryId) -> Result<(), DirectoryError> {
        let id = conversion::repository_column(repository).map_err(backend)?;
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let revealed = self
            .statements
            .query_as::<(String, String, i64)>(
                "update repositories set hidden = false where id = $1 and hidden \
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
                "select id from repositories where organisation = $1 and name = $2 \
                 and not hidden",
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
                "select organisation, name from repositories where id = $1",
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
}
