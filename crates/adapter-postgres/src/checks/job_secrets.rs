use app::domain::checks::secret::{
    ListedSecret, REPOSITORY_SECRET_BYTES_LIMIT, REPOSITORY_SECRET_COUNT_LIMIT, Sealed, SecretName,
};
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::checks::job_secrets::{JobSecrets, JobSecretsError};
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The job secrets in PostgreSQL, one row per repository and name holding the sealed value and
/// the bytes it takes in a command's environment (ADR 0111). A repository's rows go with it.
pub struct PostgresJobSecrets {
    pool: PgPool,
    statements: Statements,
}

impl PostgresJobSecrets {
    /// Job secrets over `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }
}

fn backend(error: impl ToString) -> JobSecretsError {
    JobSecretsError::Backend(error.to_string())
}

fn repository_column(repository: RepositoryId) -> Result<i64, JobSecretsError> {
    conversion::repository_column(repository).map_err(JobSecretsError::Backend)
}

fn name(text: &str) -> Result<SecretName, JobSecretsError> {
    text.parse()
        .map_err(|error| backend(format!("a stored secret's name {text:?}: {error}")))
}

#[async_trait::async_trait]
impl JobSecrets for PostgresJobSecrets {
    async fn put(
        &self,
        repository: RepositoryId,
        name: &SecretName,
        sealed: &Sealed,
        size: usize,
    ) -> Result<(), JobSecretsError> {
        let column = repository_column(repository)?;
        // A size past the column's range is past the limit too.
        let size = i32::try_from(size).map_err(|_| JobSecretsError::Full)?;
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        // Puts for one repository are serialised, so that two cannot pass its limits together.
        self.statements
            .query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("job secrets {column}"))
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        let (others, bytes) = self
            .statements
            .query_as::<(i64, i64)>(
                "select count(*), coalesce(sum(size), 0)::bigint from job_secrets \
                 where repository = $1 and name <> $2",
            )
            .bind(column)
            .bind(name.as_str())
            .fetch_one(&mut *transaction)
            .await
            .map_err(backend)?;
        let count_limit = i64::try_from(REPOSITORY_SECRET_COUNT_LIMIT).map_err(backend)?;
        let bytes_limit = i64::try_from(REPOSITORY_SECRET_BYTES_LIMIT).map_err(backend)?;
        if others + 1 > count_limit || bytes.saturating_add(i64::from(size)) > bytes_limit {
            return Err(JobSecretsError::Full);
        }
        self.statements
            .query(
                "insert into job_secrets (repository, name, sealed, size, updated_at) \
                 values ($1, $2, $3, $4, floor(extract(epoch from clock_timestamp()))::bigint) \
                 on conflict (repository, name) \
                 do update set sealed = excluded.sealed, size = excluded.size, \
                 updated_at = excluded.updated_at",
            )
            .bind(column)
            .bind(name.as_str())
            .bind(sealed.bytes())
            .bind(size)
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        transaction.commit().await.map_err(backend)?;
        Ok(())
    }

    async fn remove(
        &self,
        repository: RepositoryId,
        name: &SecretName,
    ) -> Result<bool, JobSecretsError> {
        let removed = self
            .statements
            .query("delete from job_secrets where repository = $1 and name = $2")
            .bind(repository_column(repository)?)
            .bind(name.as_str())
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        Ok(removed > 0)
    }

    async fn sealed(
        &self,
        repository: RepositoryId,
    ) -> Result<Vec<(SecretName, Sealed)>, JobSecretsError> {
        self.statements
            .query_as::<(String, Vec<u8>)>(
                "select name, sealed from job_secrets where repository = $1 \
                 order by name collate \"C\"",
            )
            .bind(repository_column(repository)?)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?
            .into_iter()
            .map(|(text, sealed)| Ok((name(&text)?, Sealed::new(sealed))))
            .collect()
    }

    async fn listed(&self, repository: RepositoryId) -> Result<Vec<ListedSecret>, JobSecretsError> {
        self.statements
            .query_as::<(String, Option<i64>)>(
                "select name, updated_at from job_secrets where repository = $1 \
                 order by name collate \"C\"",
            )
            .bind(repository_column(repository)?)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?
            .into_iter()
            .map(|(text, updated_at)| {
                Ok(ListedSecret {
                    name: name(&text)?,
                    updated_at,
                })
            })
            .collect()
    }
}
