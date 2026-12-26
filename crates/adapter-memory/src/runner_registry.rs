use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use app::domain::checks::pool::{Isolation, Pool, PoolId, PoolName, PoolRules};
use app::domain::checks::runner::{NewRegistration, Registration, RegistrationId};
use app::domain::organisation::name::{Label, OrganisationName};
use app::domain::organisation::principal::PrincipalId;
use app::port::driven::checks::runner_registry::{RunnerRegistry, RunnerRegistryError};

use crate::lock;

struct Member {
    id: RegistrationId,
    pool: PoolId,
    organisation: OrganisationName,
    principal: PrincipalId,
    labels: BTreeSet<Label>,
}

#[derive(Default)]
pub(crate) struct Registrations {
    issued: u64,
    pools_issued: u64,
    pools: Vec<(OrganisationName, Pool)>,
    held: Vec<Member>,
}

impl Registrations {
    fn pool(&self, organisation: &OrganisationName, name: &PoolName) -> Option<&Pool> {
        self.pools
            .iter()
            .find(|(owner, pool)| owner == organisation && pool.name == *name)
            .map(|(_, pool)| pool)
    }

    fn add_pool(
        &mut self,
        organisation: &OrganisationName,
        name: &PoolName,
        rules: PoolRules,
    ) -> Pool {
        self.pools_issued = self.pools_issued.saturating_add(1);
        let pool = Pool {
            id: PoolId::new(self.pools_issued),
            name: name.clone(),
            rules,
        };
        self.pools.push((organisation.clone(), pool.clone()));
        pool
    }

    /// Those of `ids` still registered whose pool a runner of `isolation` reaches.
    pub(crate) fn claiming(
        &self,
        ids: &[RegistrationId],
        isolation: Isolation,
    ) -> Vec<Registration> {
        let mut registrations = self.registrations(|member| ids.contains(&member.id));
        registrations.retain(|found| isolation >= found.pool.rules.least_isolation);
        registrations
    }

    /// The registrations `wanted` picks, each with its pool as it is now.
    fn registrations(&self, wanted: impl Fn(&Member) -> bool) -> Vec<Registration> {
        self.held
            .iter()
            .filter(|member| wanted(member))
            .filter_map(|member| {
                let (_, pool) = self.pools.iter().find(|(_, pool)| pool.id == member.pool)?;
                Some(Registration {
                    id: member.id,
                    organisation: member.organisation.clone(),
                    principal: member.principal,
                    labels: member.labels.clone(),
                    pool: pool.clone(),
                })
            })
            .collect()
    }
}

/// A runner registry in memory; it numbers registrations from 1 in registration order.
#[derive(Default)]
pub struct MemoryRunnerRegistry {
    registrations: Arc<Mutex<Registrations>>,
}

impl MemoryRunnerRegistry {
    pub(crate) fn shared(&self) -> Arc<Mutex<Registrations>> {
        Arc::clone(&self.registrations)
    }
}

#[async_trait::async_trait]
impl RunnerRegistry for MemoryRunnerRegistry {
    async fn register(
        &self,
        registration: NewRegistration,
    ) -> Result<RegistrationId, RunnerRegistryError> {
        let mut registrations = lock(&self.registrations);
        let organisation = &registration.organisation;
        let (name, made_with) = registration.placement.target();
        let existing = registrations.pool(organisation, &name).map(|pool| pool.id);
        let mut own = registrations
            .held
            .iter()
            .filter(|member| {
                member.organisation == *organisation && member.principal == registration.principal
            })
            .peekable();
        if own.peek().is_some() && !own.any(|member| Some(member.pool) == existing) {
            return Err(RunnerRegistryError::InAnotherPool(name));
        }
        let pool = match (existing, made_with) {
            (Some(pool), _) => pool,
            (None, Some(rules)) => registrations.add_pool(organisation, &name, rules).id,
            (None, None) => return Err(RunnerRegistryError::NoPool(name)),
        };
        registrations.issued = registrations.issued.saturating_add(1);
        let id = RegistrationId::new(registrations.issued);
        registrations.held.push(Member {
            id,
            pool,
            organisation: registration.organisation,
            principal: registration.principal,
            labels: registration.labels,
        });
        Ok(id)
    }

    async fn create_pool(
        &self,
        organisation: &OrganisationName,
        name: &PoolName,
        rules: PoolRules,
    ) -> Result<Pool, RunnerRegistryError> {
        let mut registrations = lock(&self.registrations);
        if registrations.pool(organisation, name).is_some() {
            return Err(RunnerRegistryError::PoolExists(name.clone()));
        }
        Ok(registrations.add_pool(organisation, name, rules))
    }

    async fn change_pool(
        &self,
        organisation: &OrganisationName,
        name: &PoolName,
        rules: PoolRules,
    ) -> Result<Pool, RunnerRegistryError> {
        let mut registrations = lock(&self.registrations);
        let (_, pool) = registrations
            .pools
            .iter_mut()
            .find(|(owner, pool)| owner == organisation && pool.name == *name)
            .ok_or_else(|| RunnerRegistryError::NoPool(name.clone()))?;
        pool.rules = rules;
        Ok(pool.clone())
    }

    async fn remove_pool(
        &self,
        organisation: &OrganisationName,
        name: &PoolName,
    ) -> Result<(), RunnerRegistryError> {
        let mut registrations = lock(&self.registrations);
        let id = registrations
            .pool(organisation, name)
            .map(|pool| pool.id)
            .ok_or_else(|| RunnerRegistryError::NoPool(name.clone()))?;
        if registrations.held.iter().any(|member| member.pool == id) {
            return Err(RunnerRegistryError::PoolInUse(name.clone()));
        }
        registrations.pools.retain(|(_, pool)| pool.id != id);
        Ok(())
    }

    async fn pools(
        &self,
        organisation: &OrganisationName,
    ) -> Result<Vec<Pool>, RunnerRegistryError> {
        let mut pools: Vec<Pool> = lock(&self.registrations)
            .pools
            .iter()
            .filter(|(owner, _)| owner == organisation)
            .map(|(_, pool)| pool.clone())
            .collect();
        pools.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(pools)
    }

    async fn remove(
        &self,
        organisation: &OrganisationName,
        id: RegistrationId,
    ) -> Result<(), RunnerRegistryError> {
        let mut registrations = lock(&self.registrations);
        let before = registrations.held.len();
        registrations
            .held
            .retain(|held| !(held.id == id && held.organisation == *organisation));
        if registrations.held.len() == before {
            return Err(RunnerRegistryError::NotFound(id));
        }
        Ok(())
    }

    async fn list(
        &self,
        organisation: &OrganisationName,
    ) -> Result<Vec<Registration>, RunnerRegistryError> {
        Ok(lock(&self.registrations).registrations(|member| member.organisation == *organisation))
    }

    async fn of_principal(
        &self,
        principal: PrincipalId,
    ) -> Result<Vec<Registration>, RunnerRegistryError> {
        Ok(lock(&self.registrations).registrations(|member| member.principal == principal))
    }
}
