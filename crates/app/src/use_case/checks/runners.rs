//! The runners driving port, served by the runner registry, the repository directory and the
//! authorisation decision it is given.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::domain::checks::pool::{Pool, PoolName, PoolRepositories, PoolRules};
use crate::domain::checks::runner::{NewRegistration, Placement, Registration, RegistrationId};
use crate::domain::organisation::name::{Label, OrganisationName};
use crate::domain::organisation::principal::{Caller, PrincipalId};
use crate::domain::organisation::spiffe::{SpiffeGrants, SpiffeId, is_trust_domain_issuer};
use crate::port::driven::checks::job_queue::JobQueue;
use crate::port::driven::checks::runner_registry::{RunnerRegistry, RunnerRegistryError};
use crate::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, Resource,
};
use crate::port::driven::organisation::principal_directory::{
    PrincipalDirectory, PrincipalDirectoryError,
};
use crate::port::driven::organisation::repository_directory::RepositoryDirectory;
use crate::port::driving::checks::runners::{
    PoolRequest, PoolRunner, Runners, RunnersError, Scope,
};
use crate::use_case::organisation::authentication::new_principal_id;
use crate::use_case::organisation::require;

/// The driven ports the runners are built over.
pub struct RunnersAdapters {
    /// Keeps the registrations.
    pub registry: Arc<dyn RunnerRegistry>,
    /// Says which instances claim, and what they hold.
    pub queue: Arc<dyn JobQueue>,
    /// Looks repositories up.
    pub directory: Arc<dyn RepositoryDirectory>,
    /// Says what callers may do.
    pub authorisation: Arc<dyn AuthorisationDecision>,
    /// Keeps the principals a registration may name.
    pub principals: Arc<dyn PrincipalDirectory>,
    /// Which SPIFFE IDs each organisation may register a runner by.
    pub spiffe: SpiffeGrants,
}

/// Runners kept in the registry the composition site passes to it, administered by the callers
/// the authorisation decision allows.
pub struct RunnersService {
    registry: Arc<dyn RunnerRegistry>,
    queue: Arc<dyn JobQueue>,
    directory: Arc<dyn RepositoryDirectory>,
    authorisation: Arc<dyn AuthorisationDecision>,
    principals: Arc<dyn PrincipalDirectory>,
    spiffe: SpiffeGrants,
}

impl RunnersService {
    /// Runners over `adapters`.
    pub fn new(adapters: RunnersAdapters) -> Self {
        let RunnersAdapters {
            registry,
            queue,
            directory,
            authorisation,
            principals,
            spiffe,
        } = adapters;
        Self {
            registry,
            queue,
            directory,
            authorisation,
            principals,
            spiffe,
        }
    }
}

impl RunnersService {
    /// Where a registration in `scope` goes in `organisation`.
    async fn placement(
        &self,
        organisation: &OrganisationName,
        scope: &Scope,
    ) -> Result<Placement, RunnersError> {
        Ok(match scope {
            Scope::Pool(name) => Placement::Pool(name.clone()),
            Scope::Organisation => Placement::Organisation,
            Scope::Repository(name) => {
                Placement::Repository(self.directory.find_repository(organisation, name).await?)
            }
        })
    }

    async fn require_admin(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
    ) -> Result<(), RunnersError> {
        let resource = Resource::Organisation(organisation.clone());
        Ok(require(
            &*self.authorisation,
            caller,
            Action::AdministerRunners,
            &resource,
        )
        .await?)
    }

    /// What `request` says, with its repositories looked up.
    async fn rules(
        &self,
        organisation: &OrganisationName,
        request: PoolRequest,
    ) -> Result<PoolRules, RunnersError> {
        let repositories = match request.repositories {
            None => PoolRepositories::All,
            Some(names) => {
                let mut listed = BTreeSet::new();
                for name in &names {
                    listed.insert(self.directory.find_repository(organisation, name).await?);
                }
                PoolRepositories::Listed(listed)
            }
        };
        Ok(PoolRules {
            repositories,
            kinds: request.kinds,
            least_isolation: request.least_isolation,
        })
    }
}

#[async_trait::async_trait]
impl Runners for RunnersService {
    async fn register(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        scope: &Scope,
        principal: PrincipalId,
        labels: BTreeSet<Label>,
    ) -> Result<RegistrationId, RunnersError> {
        self.require_admin(caller, organisation).await?;
        // Every identity linked, not the first alone: a principal a workload registration made is
        // registered by its id only where each of its SPIFFE IDs is granted the organisation, as
        // it would be by them, whether it was granted another organisation or no longer is.
        let identities = self.principals.identities(principal).await?;
        let granted = identities
            .iter()
            .filter(|identity| is_trust_domain_issuer(identity.issuer()))
            .all(|identity| {
                identity
                    .subject()
                    .parse::<SpiffeId>()
                    .is_ok_and(|id| self.spiffe.allows(&id, organisation))
            });
        if !granted {
            return Err(RunnersError::NotGranted);
        }
        let placement = self.placement(organisation, scope).await?;
        if identities.is_empty() {
            return Err(PrincipalDirectoryError::UnknownPrincipal(principal).into());
        }
        Ok(self
            .registry
            .register(NewRegistration {
                organisation: organisation.clone(),
                placement,
                principal,
                labels,
            })
            .await?)
    }

    async fn register_workload(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        scope: &Scope,
        id: &SpiffeId,
        labels: BTreeSet<Label>,
    ) -> Result<RegistrationId, RunnersError> {
        self.require_admin(caller, organisation).await?;
        // Checked before the principal is found or made, so that a refusal says nothing of
        // whether the SPIFFE ID is already registered, and leaves no principal behind.
        if !self.spiffe.allows(id, organisation) {
            return Err(RunnersError::NotGranted);
        }
        let placement = self.placement(organisation, scope).await?;
        // Checked before the principal is made, so that a registration the registry would refuse
        // for its pool leaves no principal behind.
        if let Placement::Pool(name) = &placement
            && !self
                .registry
                .pools(organisation)
                .await?
                .iter()
                .any(|pool| &pool.name == name)
        {
            return Err(RunnerRegistryError::NoPool(name.clone()).into());
        }
        let new = new_principal_id().map_err(|_| RunnersError::Entropy)?;
        let principal = self.principals.resolve(id.identity(), new).await?;
        Ok(self
            .registry
            .register(NewRegistration {
                organisation: organisation.clone(),
                placement,
                principal,
                labels,
            })
            .await?)
    }

    async fn create_pool(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PoolName,
        request: PoolRequest,
    ) -> Result<Pool, RunnersError> {
        self.require_admin(caller, organisation).await?;
        let rules = self.rules(organisation, request).await?;
        Ok(self.registry.create_pool(organisation, name, rules).await?)
    }

    async fn change_pool(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PoolName,
        request: PoolRequest,
    ) -> Result<Pool, RunnersError> {
        self.require_admin(caller, organisation).await?;
        let rules = self.rules(organisation, request).await?;
        Ok(self.registry.change_pool(organisation, name, rules).await?)
    }

    async fn remove_pool(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PoolName,
    ) -> Result<(), RunnersError> {
        self.require_admin(caller, organisation).await?;
        Ok(self.registry.remove_pool(organisation, name).await?)
    }

    async fn pools(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
    ) -> Result<Vec<Pool>, RunnersError> {
        self.require_admin(caller, organisation).await?;
        Ok(self.registry.pools(organisation).await?)
    }

    async fn pool_runners(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PoolName,
    ) -> Result<Vec<PoolRunner>, RunnersError> {
        self.require_admin(caller, organisation).await?;
        let pools = self.registry.pools(organisation).await?;
        if !pools.iter().any(|pool| pool.name == *name) {
            return Err(RunnerRegistryError::NoPool(name.clone()).into());
        }
        let mut registrations = self.registry.list(organisation).await?;
        registrations.retain(|registration| registration.pool.name == *name);
        let ids: Vec<RegistrationId> = registrations.iter().map(|found| found.id).collect();
        let instances = self.queue.instances(&ids).await?;
        Ok(registrations
            .into_iter()
            .map(|registration| PoolRunner {
                instances: instances
                    .iter()
                    .filter(|instance| instance.registration == registration.id)
                    .cloned()
                    .collect(),
                registration,
            })
            .collect())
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
