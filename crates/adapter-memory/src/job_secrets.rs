use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use app::domain::checks::secret::{
    ListedSecret, REPOSITORY_SECRET_BYTES_LIMIT, REPOSITORY_SECRET_COUNT_LIMIT, Sealed, SecretName,
};
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::checks::job_secrets::{JobSecrets, JobSecretsError};

use crate::lock;

/// What is kept of one secret: its sealed value, the bytes it takes and when it was set.
type Kept = (Sealed, usize, Option<i64>);

/// Job secrets in memory, each with the bytes it takes in a command's environment and when it
/// was set.
#[derive(Default)]
pub struct MemoryJobSecrets {
    secrets: Mutex<BTreeMap<(RepositoryId, SecretName), Kept>>,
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
            .fold((1, size), |(count, bytes), (_, (_, other, _))| {
                (count + 1, bytes.saturating_add(*other))
            });
        if count > REPOSITORY_SECRET_COUNT_LIMIT || bytes > REPOSITORY_SECRET_BYTES_LIMIT {
            return Err(JobSecretsError::Full);
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|since| i64::try_from(since.as_secs()).ok());
        secrets.insert((repository, name.clone()), (sealed.clone(), size, now));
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
            .map(|((_, name), (sealed, _, _))| (name.clone(), sealed.clone()))
            .collect())
    }

    async fn listed(&self, repository: RepositoryId) -> Result<Vec<ListedSecret>, JobSecretsError> {
        Ok(lock(&self.secrets)
            .iter()
            .filter(|((held, _), _)| *held == repository)
            .map(|((_, name), (_, _, updated_at))| ListedSecret {
                name: name.clone(),
                updated_at: *updated_at,
            })
            .collect())
    }
}
