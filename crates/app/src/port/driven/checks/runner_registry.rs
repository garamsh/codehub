//! The runner registry: the principals registered as runners.

use std::fmt;

use crate::domain::checks::pool::{Pool, PoolName, PoolRules};
use crate::domain::checks::runner::{NewRegistration, Registration, RegistrationId};
use crate::domain::organisation::name::OrganisationName;
use crate::domain::organisation::principal::PrincipalId;

/// Holds the pools and the registrations. A principal may hold several registrations, those of one
/// organisation all in one pool.
#[async_trait::async_trait]
pub trait RunnerRegistry: Send + Sync {
    /// Records `registration` and returns its identifier.
    ///
    /// # Errors
    ///
    /// [`RunnerRegistryError::NoPool`] where the placement names a pool the organisation lacks,
    /// [`RunnerRegistryError::InAnotherPool`] where the principal is registered in the
    /// organisation and in none of its registrations in that pool, and
    /// [`RunnerRegistryError::Backend`] where the registry fails.
    async fn register(
        &self,
        registration: NewRegistration,
    ) -> Result<RegistrationId, RunnerRegistryError>;

    /// Removes the registration `id` of `organisation`.
    ///
    /// # Errors
    ///
    /// [`RunnerRegistryError::NotFound`] where `organisation` has no such registration.
    async fn remove(
        &self,
        organisation: &OrganisationName,
        id: RegistrationId,
    ) -> Result<(), RunnerRegistryError>;

    /// Makes the pool `name` of `organisation`.
    ///
    /// # Errors
    ///
    /// [`RunnerRegistryError::PoolExists`] where the organisation has one of that name.
    async fn create_pool(
        &self,
        organisation: &OrganisationName,
        name: &PoolName,
        rules: PoolRules,
    ) -> Result<Pool, RunnerRegistryError>;

    /// Replaces what the pool `name` of `organisation` admits.
    ///
    /// # Errors
    ///
    /// [`RunnerRegistryError::NoPool`] where the organisation has no such pool.
    async fn change_pool(
        &self,
        organisation: &OrganisationName,
        name: &PoolName,
        rules: PoolRules,
    ) -> Result<Pool, RunnerRegistryError>;

    /// Removes the pool `name` of `organisation`.
    ///
    /// # Errors
    ///
    /// [`RunnerRegistryError::NoPool`] where the organisation has no such pool, and
    /// [`RunnerRegistryError::PoolInUse`] where it has registrations.
    async fn remove_pool(
        &self,
        organisation: &OrganisationName,
        name: &PoolName,
    ) -> Result<(), RunnerRegistryError>;

    /// The pools of `organisation`, by name.
    ///
    /// # Errors
    ///
    /// [`RunnerRegistryError::Backend`] where the registry fails.
    async fn pools(
        &self,
        organisation: &OrganisationName,
    ) -> Result<Vec<Pool>, RunnerRegistryError>;

    /// The registrations of `organisation`, oldest first.
    ///
    /// # Errors
    ///
    /// [`RunnerRegistryError::Backend`] where the registry fails.
    async fn list(
        &self,
        organisation: &OrganisationName,
    ) -> Result<Vec<Registration>, RunnerRegistryError>;

    /// The registrations of `principal` in every organisation, oldest first.
    ///
    /// # Errors
    ///
    /// [`RunnerRegistryError::Backend`] where the registry fails.
    async fn of_principal(
        &self,
        principal: PrincipalId,
    ) -> Result<Vec<Registration>, RunnerRegistryError>;
}

/// Why the runner registry refused or did not answer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum RunnerRegistryError {
    /// The organisation has no registration with this identifier.
    NotFound(RegistrationId),
    /// The organisation has no pool of this name.
    NoPool(PoolName),
    /// The organisation already has a pool of this name.
    PoolExists(PoolName),
    /// The pool has registrations.
    PoolInUse(PoolName),
    /// The principal is registered in another pool of the organisation.
    InAnotherPool(PoolName),
    /// The registry's backend failed; carries a description.
    Backend(String),
}

impl fmt::Display for RunnerRegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "no runner registration {id}"),
            Self::NoPool(name) => write!(f, "no runner pool {name}"),
            Self::PoolExists(name) => write!(f, "a runner pool {name} already exists"),
            Self::PoolInUse(name) => write!(f, "runner pool {name} has registrations"),
            Self::InAnotherPool(name) => write!(
                f,
                "the principal is registered in another pool of the organisation than {name}"
            ),
            Self::Backend(description) => write!(f, "runner registry failed: {description}"),
        }
    }
}

impl std::error::Error for RunnerRegistryError {}
