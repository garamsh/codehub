use std::collections::BTreeMap;
use std::sync::Mutex;

use app::domain::checks::secret::{Sealed, SecretName};
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::checks::job_secrets::{JobSecrets, JobSecretsError};

use crate::lock;

/// Job secrets in memory.
#[derive(Default)]
pub struct MemoryJobSecrets {
    secrets: Mutex<BTreeMap<(RepositoryId, SecretName), Sealed>>,
}

#[async_trait::async_trait]
impl JobSecrets for MemoryJobSecrets {
    async fn put(
        &self,
        repository: RepositoryId,
        name: &SecretName,
        sealed: &Sealed,
    ) -> Result<(), JobSecretsError> {
        lock(&self.secrets).insert((repository, name.clone()), sealed.clone());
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
            .map(|((_, name), sealed)| (name.clone(), sealed.clone()))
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
