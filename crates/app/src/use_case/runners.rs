//! The runners driving port, served by the runner registry, the repository directory and the
//! authorisation decision it is given.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::domain::name::{Label, OrganisationName, RepositoryName};
use crate::domain::principal::{Caller, PrincipalId};
use crate::domain::runner::{NewRegistration, Registration, RegistrationId};
use crate::port::driven::authorisation_decision::{Action, AuthorisationDecision, Resource};
use crate::port::driven::principal_directory::PrincipalDirectory;
use crate::port::driven::repository_directory::RepositoryDirectory;
use crate::port::driven::runner_registry::RunnerRegistry;
use crate::port::driving::runners::{Runners, RunnersError};
use crate::use_case::access::require;
use crate::use_case::principals::known_principal;

/// The driven ports the runners are built over.
pub struct RunnersAdapters {
    /// Keeps the registrations.
    pub registry: Arc<dyn RunnerRegistry>,
    /// Looks repositories up.
    pub directory: Arc<dyn RepositoryDirectory>,
    /// Says what callers may do.
    pub authorisation: Arc<dyn AuthorisationDecision>,
    /// Keeps the principals a registration may name.
    pub principals: Arc<dyn PrincipalDirectory>,
}

/// Runners kept in the registry the composition site passes to it, administered by the callers
/// the authorisation decision allows.
pub struct RunnersService {
    registry: Arc<dyn RunnerRegistry>,
    directory: Arc<dyn RepositoryDirectory>,
    authorisation: Arc<dyn AuthorisationDecision>,
    principals: Arc<dyn PrincipalDirectory>,
}

impl RunnersService {
    /// Runners over `adapters`.
    pub fn new(adapters: RunnersAdapters) -> Self {
        let RunnersAdapters {
            registry,
            directory,
            authorisation,
            principals,
        } = adapters;
        Self {
            registry,
            directory,
            authorisation,
            principals,
        }
    }
}

impl RunnersService {
    async fn require_admin(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
    ) -> Result<(), RunnersError> {
        let resource = Resource::Organisation(organisation.clone());
        Ok(require(
            &*self.authorisation,
            caller.principal(),
            Action::AdministerRunners,
            &resource,
        )
        .await?)
    }
}

#[async_trait::async_trait]
impl Runners for RunnersService {
    async fn register(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: Option<&RepositoryName>,
        principal: PrincipalId,
        labels: BTreeSet<Label>,
    ) -> Result<RegistrationId, RunnersError> {
        self.require_admin(caller, organisation).await?;
        let repository = match repository {
            Some(name) => Some(self.directory.find_repository(organisation, name).await?),
            None => None,
        };
        known_principal(&*self.principals, principal).await?;
        Ok(self
            .registry
            .register(NewRegistration {
                organisation: organisation.clone(),
                repository,
                principal,
                labels,
            })
            .await?)
    }

    async fn remove(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        id: RegistrationId,
    ) -> Result<(), RunnersError> {
        self.require_admin(caller, organisation).await?;
        Ok(self.registry.remove(organisation, id).await?)
    }

    async fn list(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
    ) -> Result<Vec<Registration>, RunnersError> {
        self.require_admin(caller, organisation).await?;
        Ok(self.registry.list(organisation).await?)
    }
}
