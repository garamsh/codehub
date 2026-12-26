//! Runner registrations of an organisation.

use std::collections::BTreeSet;
use std::sync::Arc;

use app::domain::checks::job::JobId;
use app::domain::checks::pool::{Isolation, Pool, PoolKinds, PoolName, PoolRepositories};
use app::domain::checks::runner::{Registration, RegistrationId};
use app::domain::organisation::name::{Label, RepositoryName};
use app::port::driven::checks::runner_registry::RunnerRegistryError;
use app::port::driving::checks::runners::{PoolRequest, PoolRunner, Scope};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::ApiState;
use crate::extract::{Authenticated, Body, Params, parse};
use crate::problem::Problem;

/// A registration as a request asks for it: the runner is named by its principal's id, or by the
/// SPIFFE ID of the X.509-SVID it presents, for a runner that has not yet called (issue #436).
#[derive(Deserialize)]
pub struct NewRunner {
    principal: Option<String>,
    spiffe_id: Option<String>,
    labels: Vec<String>,
    repository: Option<String>,
    pool: Option<String>,
}

#[derive(Serialize)]
pub struct RegistrationBody {
    id: u64,
    organisation: String,
    pool: String,
    /// The pool's repository where it admits exactly one.
    repository_id: Option<u64>,
    principal: String,
    labels: Vec<String>,
}

#[derive(Serialize)]
pub struct RegistrationsBody {
    runners: Vec<RegistrationBody>,
}

impl From<Registration> for RegistrationBody {
    fn from(registration: Registration) -> Self {
        let repository_id = match &registration.pool.rules.repositories {
            PoolRepositories::Listed(listed) if listed.len() == 1 => {
                listed.first().map(|repository| repository.value())
            }
            PoolRepositories::Listed(_) | PoolRepositories::All => None,
        };
        Self {
            id: registration.id.value(),
            organisation: registration.organisation.to_string(),
            pool: registration.pool.name.to_string(),
            repository_id,
            principal: registration.principal.to_string(),
            labels: registration
                .labels
                .iter()
                .map(ToString::to_string)
                .collect(),
        }
    }
}

/// What a pool admits, as a request says it.
#[derive(Deserialize)]
pub struct PoolRulesBody {
    /// The repositories by name; absent for all of them.
    repositories: Option<Vec<String>>,
    kinds: String,
    least_isolation: String,
}

impl PoolRulesBody {
    fn request(self) -> Result<PoolRequest, Problem> {
        let repositories = self
            .repositories
            .map(|names| {
                names
                    .iter()
                    .map(|name| parse::<RepositoryName>("repository name", name))
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;
        Ok(PoolRequest {
            repositories,
            kinds: parse::<PoolKinds>("pool kind", &self.kinds)?,
            least_isolation: parse::<Isolation>("isolation", &self.least_isolation)?,
        })
    }
}

#[derive(Deserialize)]
pub struct NewPool {
    name: String,
    #[serde(flatten)]
    rules: PoolRulesBody,
}

#[derive(Serialize)]
pub struct PoolBody {
    name: String,
    /// `null` for every repository.
    repository_ids: Option<Vec<u64>>,
    kinds: &'static str,
    least_isolation: &'static str,
}

impl From<Pool> for PoolBody {
    fn from(pool: Pool) -> Self {
        let repository_ids = match pool.rules.repositories {
            PoolRepositories::All => None,
            PoolRepositories::Listed(listed) => Some(
                listed
                    .into_iter()
                    .map(|repository| repository.value())
                    .collect(),
            ),
        };
        Self {
            name: pool.name.to_string(),
            repository_ids,
            kinds: pool.rules.kinds.as_str(),
            least_isolation: pool.rules.least_isolation.as_str(),
        }
    }
}

#[derive(Serialize)]
pub struct PoolsBody {
    pools: Vec<PoolBody>,
}

#[derive(Serialize)]
pub struct InstanceBody {
    name: String,
    /// The last claim or heartbeat, in seconds since 1970-01-01T00:00:00Z.
    seen_at: i64,
    jobs: Vec<u64>,
}

#[derive(Serialize)]
pub struct PoolRunnerBody {
    #[serde(flatten)]
    registration: RegistrationBody,
    instances: Vec<InstanceBody>,
}

#[derive(Serialize)]
pub struct PoolRunnersBody {
    runners: Vec<PoolRunnerBody>,
}

impl From<PoolRunner> for PoolRunnerBody {
    fn from(runner: PoolRunner) -> Self {
        Self {
            registration: runner.registration.into(),
            instances: runner
                .instances
                .into_iter()
                .map(|instance| InstanceBody {
                    name: instance.name.to_string(),
                    seen_at: instance.seen_at,
                    jobs: instance.holds.into_iter().map(JobId::value).collect(),
                })
                .collect(),
        }
    }
}

/// Where a registration goes: a pool, or no named pool for one repository or all of them.
fn scope(pool: Option<&str>, repository: Option<&str>) -> Result<Scope, Problem> {
    match (pool, repository) {
        (Some(pool), None) => Ok(Scope::Pool(parse::<PoolName>("pool name", pool)?)),
        (None, Some(repository)) => Ok(Scope::Repository(parse::<RepositoryName>(
            "repository name",
            repository,
        )?)),
        (None, None) => Ok(Scope::Organisation),
        (Some(_), Some(_)) => Err(Problem::bad_request(
            "a registration names a pool or a repository, not both".to_owned(),
        )),
    }
}

pub async fn register(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params(organisation): Params<String>,
    Body(new): Body<NewRunner>,
) -> Result<(StatusCode, Json<RegistrationBody>), Problem> {
    let name = parse("organisation name", &organisation)?;
    let labels = new
        .labels
        .iter()
        .map(|label| parse::<Label>("label", label))
        .collect::<Result<BTreeSet<_>, _>>()?;
    let scope = scope(new.pool.as_deref(), new.repository.as_deref())?;
    let id = match (new.principal.as_deref(), new.spiffe_id.as_deref()) {
        (Some(principal), None) => {
            let principal = parse("principal id", principal)?;
            ports
                .runners
                .register(&caller, &name, &scope, principal, labels)
                .await?
        }
        (None, Some(spiffe_id)) => {
            let spiffe_id = parse("SPIFFE ID", spiffe_id)?;
            ports
                .runners
                .register_workload(&caller, &name, &scope, &spiffe_id, labels)
                .await?
        }
        (Some(_), Some(_)) | (None, None) => {
            return Err(Problem::bad_request(
                "a runner is named by exactly one of principal and spiffe_id",
            ));
        }
    };
    let registration = ports
        .runners
        .list(&caller, &name)
        .await?
        .into_iter()
        .find(|registration| registration.id == id)
        // Removed between the two calls.
        .ok_or_else(|| Problem::failed(&RunnerRegistryError::NotFound(id)))?;
    Ok((StatusCode::CREATED, Json(registration.into())))
}

pub async fn create_pool(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params(organisation): Params<String>,
    Body(new): Body<NewPool>,
) -> Result<(StatusCode, Json<PoolBody>), Problem> {
    let pool = ports
        .runners
        .create_pool(
            &caller,
            &parse("organisation name", &organisation)?,
            &parse::<PoolName>("pool name", &new.name)?,
            new.rules.request()?,
        )
        .await?;
    Ok((StatusCode::CREATED, Json(pool.into())))
}

pub async fn change_pool(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, pool)): Params<(String, String)>,
    Body(rules): Body<PoolRulesBody>,
) -> Result<Json<PoolBody>, Problem> {
    let pool = ports
        .runners
        .change_pool(
            &caller,
            &parse("organisation name", &organisation)?,
            &parse::<PoolName>("pool name", &pool)?,
            rules.request()?,
        )
        .await?;
    Ok(Json(pool.into()))
}

pub async fn remove_pool(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, pool)): Params<(String, String)>,
) -> Result<StatusCode, Problem> {
    ports
        .runners
        .remove_pool(
            &caller,
            &parse("organisation name", &organisation)?,
            &parse::<PoolName>("pool name", &pool)?,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn pools(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params(organisation): Params<String>,
) -> Result<Json<PoolsBody>, Problem> {
    let pools = ports
        .runners
        .pools(&caller, &parse("organisation name", &organisation)?)
        .await?;
    Ok(Json(PoolsBody {
        pools: pools.into_iter().map(Into::into).collect(),
    }))
}

pub async fn pool_runners(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, pool)): Params<(String, String)>,
) -> Result<Json<PoolRunnersBody>, Problem> {
    let runners = ports
        .runners
        .pool_runners(
            &caller,
            &parse("organisation name", &organisation)?,
            &parse::<PoolName>("pool name", &pool)?,
        )
        .await?;
    Ok(Json(PoolRunnersBody {
        runners: runners.into_iter().map(Into::into).collect(),
    }))
}

pub async fn list(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params(organisation): Params<String>,
) -> Result<Json<RegistrationsBody>, Problem> {
    let registrations = ports
        .runners
        .list(&caller, &parse("organisation name", &organisation)?)
        .await?;
    Ok(Json(RegistrationsBody {
        runners: registrations.into_iter().map(Into::into).collect(),
    }))
}

pub async fn remove(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, id)): Params<(String, u64)>,
) -> Result<StatusCode, Problem> {
    ports
        .runners
        .remove(
            &caller,
            &parse("organisation name", &organisation)?,
            RegistrationId::new(id),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
