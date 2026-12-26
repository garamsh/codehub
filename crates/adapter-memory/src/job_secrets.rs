use std::collections::BTreeMap;
use std::sync::Mutex;

use app::domain::checks::secret::{
    REPOSITORY_SECRET_BYTES_LIMIT, REPOSITORY_SECRET_COUNT_LIMIT, Sealed, SecretName,
};
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::checks::job_secrets::{JobSecrets, JobSecretsError};

use crate::lock;

/// Job secrets in memory, each with the bytes it takes in a command's environment.
#[derive(Default)]
pub struct MemoryJobSecrets {
    secrets: Mutex<BTreeMap<(RepositoryId, SecretName), (Sealed, usize)>>,
}

#[async_trait::async_trait]
impl JobSecrets for MemoryJobSecrets {
    async fn put(
        &self,
        repository: RepositoryId,
        name: &SecretName,
        sealed: &Sealed,
        size: usize,
    ) -> Result<(), JobSecretsError> {
        let mut secrets = lock(&self.secrets);
        let (count, bytes) = secrets
            .iter()
            .filter(|((held, other), _)| *held == repository && other != name)
            .fold((1, size), |(count, bytes), (_, (_, other))| {
                (count + 1, bytes.saturating_add(*other))
            });
        if count > REPOSITORY_SECRET_COUNT_LIMIT || bytes > REPOSITORY_SECRET_BYTES_LIMIT {
            return Err(JobSecretsError::Full);
        }
        secrets.insert((repository, name.clone()), (sealed.clone(), size));
        Ok(())
    }

    async fn remove(
        &self,
        repository: RepositoryId,
        name: &SecretName,
    ) -> Result<bool, JobSecretsError> {
        Ok(lock(&self.secrets)
            .remove(&(repository, name.clone()))
            .is_some())
    }

    async fn sealed(
        &self,
        repository: RepositoryId,
    ) -> Result<Vec<(SecretName, Sealed)>, JobSecretsError> {
        Ok(lock(&self.secrets)
            .iter()
            .filter(|((held, _), _)| *held == repository)
            .map(|((_, name), (sealed, _))| (name.clone(), sealed.clone()))
            .collect())
    }

    async fn names(&self, repository: RepositoryId) -> Result<Vec<SecretName>, JobSecretsError> {
        Ok(lock(&self.secrets)
            .keys()
            .filter(|(held, _)| *held == repository)
            .map(|(_, name)| name.clone())
            .collect())
    }
}
