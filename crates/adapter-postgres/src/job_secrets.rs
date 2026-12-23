use app::domain::checks::secret::{Sealed, SecretName};
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::checks::job_secrets::{JobSecrets, JobSecretsError};
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The job secrets in PostgreSQL, one row per repository and name holding the sealed value
/// (ADR 0111). A repository's rows go with it.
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
    ) -> Result<(), JobSecretsError> {
        self.statements
            .query(
                "insert into job_secrets (repository, name, sealed) values ($1, $2, $3) \
                 on conflict (repository, name) do update set sealed = excluded.sealed",
            )
            .bind(repository_column(repository)?)
            .bind(name.as_str())
            .bind(sealed.bytes())
            .execute(&self.pool)
            .await
            .map_err(backend)?;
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

    async fn names(&self, repository: RepositoryId) -> Result<Vec<SecretName>, JobSecretsError> {
        self.statements
            .query_scalar::<String>(
                "select name from job_secrets where repository = $1 order by name collate \"C\"",
            )
            .bind(repository_column(repository)?)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?
            .iter()
            .map(|text| name(text))
            .collect()
    }
}
