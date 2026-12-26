//! The secrets driving port, over the job secrets, their sealer, the repository directory and the
//! authorisation decision (ADR 0095, ADR 0111).

use std::sync::Arc;

use crate::domain::access::principal::Caller;
use crate::domain::checks::secret::{SecretName, SecretValue, environment_size};
use crate::domain::tenancy::repository::RepositoryId;
use crate::port::driven::access::authorisation_decision::{
    Action, AuthorisationDecision, Resource,
};
use crate::port::driven::checks::job_secrets::JobSecrets;
use crate::port::driven::checks::secret_sealer::SecretSealer;
use crate::port::driven::tenancy::repository_directory::RepositoryDirectory;
use crate::port::driving::checks::secrets::{Secrets, SecretsError};
use crate::use_case::access::{readable_repository, require};

/// Where job secrets are kept and what seals them; `sealer` is `None` where no key is configured,
/// and then no secret can be set or opened (issue #447 item 23).
#[derive(Clone)]
pub struct JobSecretVault {
    /// Holds the sealed values.
    pub store: Arc<dyn JobSecrets>,
    /// Seals and opens them.
    pub sealer: Option<Arc<dyn SecretSealer>>,
}

/// The driven ports the secrets port is built over.
pub struct SecretsAdapters {
    /// Finds the repositories.
    pub directory: Arc<dyn RepositoryDirectory>,
    /// Says what callers may do.
    pub authorisation: Arc<dyn AuthorisationDecision>,
    /// Keeps the secrets.
    pub vault: JobSecretVault,
}

/// Serves [`Secrets`].
pub struct SecretsService {
    directory: Arc<dyn RepositoryDirectory>,
    authorisation: Arc<dyn AuthorisationDecision>,
    vault: JobSecretVault,
}

impl SecretsService {
    /// The service over `adapters`.
    #[must_use]
    pub fn new(adapters: SecretsAdapters) -> Self {
        let SecretsAdapters {
            directory,
            authorisation,
            vault,
        } = adapters;
        Self {
            directory,
            authorisation,
            vault,
        }
    }

    /// Requires that no bot acts for `caller`, and that `caller` may read `repository` and holds
    /// `secrets` on it. A bot is refused before the decision point is asked: until a bot token's
    /// scopes are checked, the decision point would answer for the principal's grants (issue
    /// #474).
    async fn require_secrets(
        &self,
        caller: &Caller,
        repository: RepositoryId,
    ) -> Result<(), SecretsError> {
        if caller.act().is_some() {
            return Err(SecretsError::Acting);
        }
        let (organisation, name) = readable_repository(
            &*self.directory,
            &*self.authorisation,
            caller.principal(),
            repository,
        )
        .await?;
        require(
            &*self.authorisation,
            caller.principal(),
            Action::Secrets,
            &Resource::Repository {
                organisation,
                name,
                repository,
            },
        )
        .await?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl Secrets for SecretsService {
    async fn set(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        name: &SecretName,
        value: SecretValue,
    ) -> Result<(), SecretsError> {
        self.require_secrets(caller, repository).await?;
        let sealer = self.vault.sealer.as_ref().ok_or(SecretsError::Disabled)?;
        let size = environment_size(name, &value);
        let sealed = sealer.seal(repository, name, &value).await?;
        self.vault
            .store
            .put(repository, name, &sealed, size)
            .await?;
        Ok(())
    }

    async fn remove(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        name: &SecretName,
    ) -> Result<(), SecretsError> {
        self.require_secrets(caller, repository).await?;
        if self.vault.store.remove(repository, name).await? {
            Ok(())
        } else {
            Err(SecretsError::NotFound(name.clone()))
        }
    }

    async fn list(
        &self,
        caller: &Caller,
        repository: RepositoryId,
    ) -> Result<Vec<SecretName>, SecretsError> {
        self.require_secrets(caller, repository).await?;
        Ok(self.vault.store.names(repository).await?)
    }
}
