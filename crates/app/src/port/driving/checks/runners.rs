//! Runners: the principals an organisation registers to run its checks.

use std::collections::BTreeSet;
use std::fmt;

use crate::domain::checks::pool::{InstanceRecord, Isolation, Pool, PoolKinds, PoolName};
use crate::domain::checks::runner::{Registration, RegistrationId};
use crate::domain::organisation::name::{Label, OrganisationName, RepositoryName};
use crate::domain::organisation::principal::{Caller, PrincipalId};
use crate::domain::organisation::spiffe::SpiffeId;
use crate::port::driven::checks::job_queue::JobQueueError;
use crate::port::driven::checks::runner_registry::RunnerRegistryError;
use crate::port::driven::organisation::principal_directory::PrincipalDirectoryError;
use crate::port::driven::organisation::repository_directory::DirectoryError;
use crate::port::driving::organisation::AccessError;

/// Which pool a registration joins, as the caller says it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Scope {
    /// The pool of this name.
    Pool(PoolName),
    /// No named pool, for every repository of the organisation.
    Organisation,
    /// No named pool, for this repository alone.
    Repository(RepositoryName),
}

/// What a caller says a pool admits.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PoolRequest {
    /// The repositories by name; `None` for all of them.
    pub repositories: Option<Vec<RepositoryName>>,
    /// The kinds of job.
    pub kinds: PoolKinds,
    /// The weakest isolation a runner may state.
    pub least_isolation: Isolation,
}

/// A registration of a pool and what the server last heard from its instances.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PoolRunner {
    /// The registration.
    pub registration: Registration,
    /// Its instances, by name.
    pub instances: Vec<InstanceRecord>,
}

/// What the outside asks of an organisation's runners. Each operation needs the caller to be
/// allowed to administer the organisation's runners.
#[async_trait::async_trait]
pub trait Runners: Send + Sync {
    /// Registers `principal` as a runner of `organisation` offering `labels`, in the pool
    /// `scope` says. Returns the registration's identifier.
    ///
    /// # Errors
    ///
    /// [`RunnersError::Access`] where `caller` may not administer the runners of `organisation`,
    /// [`RunnersError::Directory`] with [`DirectoryError::RepositoryNotFound`] where
    /// `organisation` holds no such repository, [`RunnersError::Registry`] with
    /// [`RunnerRegistryError::NoPool`] or [`RunnerRegistryError::InAnotherPool`], and
    /// [`RunnersError::Principals`] with [`PrincipalDirectoryError::UnknownPrincipal`] where no
    /// principal has the id `principal`, and [`RunnersError::NotGranted`] where a SPIFFE ID linked
    /// to `principal` is not one the operator granted `organisation`.
    async fn register(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        scope: &Scope,
        principal: PrincipalId,
        labels: BTreeSet<Label>,
    ) -> Result<RegistrationId, RunnersError>;

    /// Registers the principal the SPIFFE ID `id` is linked to as a runner, as
    /// [`Runners::register`] does, for a runner that has not yet called and so has no principal's
    /// id: where `id` is linked to none, a new principal is made with `id` as its one linked
    /// identity (issue #436). No principal is made where the caller may not register, or where
    /// the scope names a repository or a pool the organisation lacks.
    ///
    /// # Errors
    ///
    /// As [`Runners::register`], with [`RunnersError::Principals`] where the principal directory
    /// fails, and [`RunnersError::Entropy`] where no new principal's id could be drawn.
    async fn register_workload(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        scope: &Scope,
        id: &SpiffeId,
        labels: BTreeSet<Label>,
    ) -> Result<RegistrationId, RunnersError>;

    /// Makes the pool `name` of `organisation`.
    ///
    /// # Errors
    ///
    /// [`RunnersError::Access`] as above, [`RunnersError::Directory`] where a listed repository
    /// is not the organisation's, and [`RunnersError::Registry`] with
    /// [`RunnerRegistryError::PoolExists`].
    async fn create_pool(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PoolName,
        request: PoolRequest,
    ) -> Result<Pool, RunnersError>;

    /// Replaces what the pool `name` admits.
    ///
    /// # Errors
    ///
    /// As [`Runners::create_pool`], with [`RunnerRegistryError::NoPool`] for the registry's.
    async fn change_pool(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PoolName,
        request: PoolRequest,
    ) -> Result<Pool, RunnersError>;

    /// Removes the pool `name`.
    ///
    /// # Errors
    ///
    /// [`RunnersError::Access`] as above, and [`RunnersError::Registry`] with
    /// [`RunnerRegistryError::NoPool`] or [`RunnerRegistryError::PoolInUse`].
    async fn remove_pool(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PoolName,
    ) -> Result<(), RunnersError>;

    /// The pools of `organisation`, by name.
    ///
    /// # Errors
    ///
    /// [`RunnersError::Access`] as above.
    async fn pools(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
    ) -> Result<Vec<Pool>, RunnersError>;

    /// The registrations in the pool `name`, oldest first, each with its instances.
    ///
    /// # Errors
    ///
    /// [`RunnersError::Access`] as above, and [`RunnersError::Registry`] with
    /// [`RunnerRegistryError::NoPool`].
    async fn pool_runners(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PoolName,
    ) -> Result<Vec<PoolRunner>, RunnersError>;

    /// Removes the registration `id` of `organisation`.
    ///
    /// # Errors
    ///
    /// [`RunnersError::Access`] where `caller` may not administer the runners of `organisation`,
    /// and [`RunnersError::Registry`] with [`RunnerRegistryError::NotFound`] where it has no such
    /// registration.
    async fn remove(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        id: RegistrationId,
    ) -> Result<(), RunnersError>;

    /// The registrations of `organisation`, oldest first.
    ///
    /// # Errors
    ///
    /// [`RunnersError::Access`] where `caller` may not administer the runners of `organisation`.
    async fn list(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
    ) -> Result<Vec<Registration>, RunnersError>;
}

/// Why the runners were not changed or listed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum RunnersError {
    /// The caller may not administer the organisation's runners.
    Access(AccessError),
    /// The repository directory refused or failed.
    Directory(DirectoryError),
    /// The runner registry refused or failed.
    Registry(RunnerRegistryError),
    /// The job queue, which holds the instances, failed.
    Queue(JobQueueError),
    /// The principal directory refused or failed.
    Principals(PrincipalDirectoryError),
    /// The system's random number generator failed to draw a new principal's id.
    Entropy,
    /// The SPIFFE ID is not one the operator granted the organisation.
    NotGranted,
}

impl fmt::Display for RunnersError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Access(error) => write!(f, "{error}"),
            Self::Directory(error) => write!(f, "{error}"),
            Self::Registry(error) => write!(f, "{error}"),
            Self::Queue(error) => write!(f, "{error}"),
            Self::Principals(error) => write!(f, "{error}"),
            Self::Entropy => f.write_str("no random bytes for a new principal's id"),
            Self::NotGranted => {
                f.write_str("the organisation may not register a runner by this SPIFFE ID")
            }
        }
    }
}

impl std::error::Error for RunnersError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Access(error) => Some(error),
            Self::Directory(error) => Some(error),
            Self::Registry(error) => Some(error),
            Self::Queue(error) => Some(error),
            Self::Principals(error) => Some(error),
            Self::Entropy | Self::NotGranted => None,
        }
    }
}

impl From<AccessError> for RunnersError {
    fn from(error: AccessError) -> Self {
        Self::Access(error)
    }
}

impl From<DirectoryError> for RunnersError {
    fn from(error: DirectoryError) -> Self {
        Self::Directory(error)
    }
}

impl From<RunnerRegistryError> for RunnersError {
    fn from(error: RunnerRegistryError) -> Self {
        Self::Registry(error)
    }
}

impl From<JobQueueError> for RunnersError {
    fn from(error: JobQueueError) -> Self {
        Self::Queue(error)
    }
}

impl From<PrincipalDirectoryError> for RunnersError {
    fn from(error: PrincipalDirectoryError) -> Self {
        Self::Principals(error)
    }
}
