use app::domain::name::OrganisationName;
use app::domain::pool::{Pool, PoolId, PoolName, PoolRepositories, PoolRules};
use app::domain::principal::Principal;
use app::domain::runner::{NewRegistration, Placement, Registration, RegistrationId};
use app::port::driven::runner_registry::{RunnerRegistry, RunnerRegistryError};
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The runner registry in PostgreSQL; it numbers registrations from 1 in registration order,
/// leaving gaps where a registration was refused.
pub struct PostgresRunnerRegistry {
    pool: PgPool,
    statements: Statements,
}

impl PostgresRunnerRegistry {
    /// A runner registry over `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }
}

fn backend(error: impl ToString) -> RunnerRegistryError {
    RunnerRegistryError::Backend(error.to_string())
}

type PoolRow = (i64, String, Option<Vec<i64>>, String, String);

fn pool(row: PoolRow) -> Result<Pool, RunnerRegistryError> {
    let (id, name, repositories, kinds, isolation) = row;
    let repositories = match repositories {
        None => PoolRepositories::All,
        Some(listed) => PoolRepositories::Listed(
            listed
                .into_iter()
                .map(conversion::repository)
                .collect::<Result<_, _>>()
                .map_err(backend)?,
        ),
    };
    Ok(Pool {
        id: PoolId::new(u64::try_from(id).map_err(backend)?),
        name: name.parse().map_err(backend)?,
        rules: PoolRules {
            repositories,
            kinds: kinds.parse().map_err(backend)?,
            least_isolation: isolation.parse().map_err(backend)?,
        },
    })
}

fn repositories_column(
    repositories: &PoolRepositories,
) -> Result<Option<Vec<i64>>, RunnerRegistryError> {
    match repositories {
        PoolRepositories::All => Ok(None),
        PoolRepositories::Listed(listed) => listed
            .iter()
            .map(|repository| conversion::repository_column(*repository).map_err(backend))
            .collect::<Result<_, _>>()
            .map(Some),
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    organisation: String,
    issuer: String,
    subject: String,
    labels: Vec<String>,
    pool: i64,
    name: String,
    repositories: Option<Vec<i64>>,
    kinds: String,
    isolation: String,
}

fn registration(row: Row) -> Result<Registration, RunnerRegistryError> {
    Ok(Registration {
        id: conversion::registration(row.id).map_err(backend)?,
        organisation: row.organisation.parse().map_err(backend)?,
        principal: Principal::new(&row.issuer, &row.subject).map_err(backend)?,
        labels: conversion::labels(&row.labels).map_err(backend)?,
        pool: pool((
            row.pool,
            row.name,
            row.repositories,
            row.kinds,
            row.isolation,
        ))?,
    })
}

macro_rules! registrations {
    ($filter:literal) => {
        concat!(
            "select r.id, r.organisation, r.issuer, r.subject, r.labels, p.id as pool, p.name, \
             p.repositories, p.kinds, p.isolation \
             from runner_registrations r join runner_pools p on p.id = r.pool where ",
            $filter,
            " order by r.id"
        )
    };
}

#[async_trait::async_trait]
impl RunnerRegistry for PostgresRunnerRegistry {
    async fn register(
        &self,
        registration: NewRegistration,
    ) -> Result<RegistrationId, RunnerRegistryError> {
        let organisation = registration.organisation.as_str();
        let principal = &registration.principal;
        let (name, _) = registration.placement.target();
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        // Registrations of one principal are serialised, so two cannot put it in two pools.
        self.statements
            .query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!(
                "runner {organisation} {} {}",
                principal.issuer(),
                principal.subject()
            ))
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        // Without a named pool the trigger `assign_runner_pool` picks it from the repository
        // column, as it does for the previous release's inserts.
        let (named, repository) = match &registration.placement {
            Placement::Pool(name) => {
                let named = self
                    .statements
                    .query_scalar::<i64>(
                        "select id from runner_pools where organisation = $1 and name = $2 \
                         for share",
                    )
                    .bind(organisation)
                    .bind(name.as_str())
                    .fetch_optional(&mut *transaction)
                    .await
                    .map_err(backend)?
                    .ok_or_else(|| RunnerRegistryError::NoPool(name.clone()))?;
                (Some(named), None)
            }
            Placement::Organisation => (None, None),
            Placement::Repository(repository) => (
                None,
                Some(conversion::repository_column(*repository).map_err(backend)?),
            ),
        };
        let elsewhere = self
            .statements
            .query_scalar::<bool>(
                "select count(*) > 0 and count(*) filter (where p.name = $4) = 0 \
                 from runner_registrations r join runner_pools p on p.id = r.pool \
                 where r.organisation = $1 and r.issuer = $2 and r.subject = $3",
            )
            .bind(organisation)
            .bind(principal.issuer())
            .bind(principal.subject())
            .bind(name.as_str())
            .fetch_one(&mut *transaction)
            .await
            .map_err(backend)?;
        if elsewhere {
            return Err(RunnerRegistryError::InAnotherPool(name));
        }
        let id = self
            .statements
            .query_scalar::<i64>(
                "insert into runner_registrations \
                 (organisation, repository, issuer, subject, labels, pool) \
                 values ($1, $2, $3, $4, $5, $6) returning id",
            )
            .bind(organisation)
            .bind(repository)
            .bind(principal.issuer())
            .bind(principal.subject())
            .bind(conversion::labels_column(&registration.labels))
            .bind(named)
            .fetch_one(&mut *transaction)
            .await
            .map_err(backend)?;
        transaction.commit().await.map_err(backend)?;
        conversion::registration(id).map_err(backend)
    }

    async fn create_pool(
        &self,
        organisation: &OrganisationName,
        name: &PoolName,
        rules: PoolRules,
    ) -> Result<Pool, RunnerRegistryError> {
        self.statements
            .query_as::<PoolRow>(
                "insert into runner_pools (organisation, name, repositories, kinds, isolation) \
                 values ($1, $2, $3, $4, $5) on conflict (organisation, name) do nothing \
                 returning id, name, repositories, kinds, isolation",
            )
            .bind(organisation.as_str())
            .bind(name.as_str())
            .bind(repositories_column(&rules.repositories)?)
            .bind(rules.kinds.as_str())
            .bind(rules.least_isolation.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?
            .ok_or_else(|| RunnerRegistryError::PoolExists(name.clone()))
            .and_then(pool)
    }

    async fn change_pool(
        &self,
        organisation: &OrganisationName,
        name: &PoolName,
        rules: PoolRules,
    ) -> Result<Pool, RunnerRegistryError> {
        self.statements
            .query_as::<PoolRow>(
                "update runner_pools set repositories = $3, kinds = $4, isolation = $5 \
                 where organisation = $1 and name = $2 \
                 returning id, name, repositories, kinds, isolation",
            )
            .bind(organisation.as_str())
            .bind(name.as_str())
            .bind(repositories_column(&rules.repositories)?)
            .bind(rules.kinds.as_str())
            .bind(rules.least_isolation.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?
            .ok_or_else(|| RunnerRegistryError::NoPool(name.clone()))
            .and_then(pool)
    }

    async fn remove_pool(
        &self,
        organisation: &OrganisationName,
        name: &PoolName,
    ) -> Result<(), RunnerRegistryError> {
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        // The row lock holds off a registration naming the pool until this ends.
        let id = self
            .statements
            .query_scalar::<i64>(
                "select id from runner_pools where organisation = $1 and name = $2 for update",
            )
            .bind(organisation.as_str())
            .bind(name.as_str())
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?
            .ok_or_else(|| RunnerRegistryError::NoPool(name.clone()))?;
        let used = self
            .statements
            .query_scalar::<bool>(
                "select exists (select 1 from runner_registrations where pool = $1)",
            )
            .bind(id)
            .fetch_one(&mut *transaction)
            .await
            .map_err(backend)?;
        if used {
            return Err(RunnerRegistryError::PoolInUse(name.clone()));
        }
        self.statements
            .query("delete from runner_pools where id = $1")
            .bind(id)
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        transaction.commit().await.map_err(backend)
    }

    async fn pools(
        &self,
        organisation: &OrganisationName,
    ) -> Result<Vec<Pool>, RunnerRegistryError> {
        self.statements
            .query_as::<PoolRow>(
                "select id, name, repositories, kinds, isolation from runner_pools \
                 where organisation = $1 order by name collate \"C\"",
            )
            .bind(organisation.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?
            .into_iter()
            .map(pool)
            .collect()
    }
    async fn remove(
        &self,
        organisation: &OrganisationName,
        id: RegistrationId,
    ) -> Result<(), RunnerRegistryError> {
        let removed = self
            .statements
            .query("delete from runner_registrations where id = $1 and organisation = $2")
            .bind(conversion::number_column(id.value(), "registration").map_err(backend)?)
            .bind(organisation.as_str())
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        if removed == 0 {
            return Err(RunnerRegistryError::NotFound(id));
        }
        Ok(())
    }

    async fn list(
        &self,
        organisation: &OrganisationName,
    ) -> Result<Vec<Registration>, RunnerRegistryError> {
        self.statements
            .query_as::<Row>(registrations!("r.organisation = $1"))
            .bind(organisation.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?
            .into_iter()
            .map(registration)
            .collect()
    }

    async fn of_principal(
        &self,
        principal: &Principal,
    ) -> Result<Vec<Registration>, RunnerRegistryError> {
        self.statements
            .query_as::<Row>(registrations!("r.issuer = $1 and r.subject = $2"))
            .bind(principal.issuer())
            .bind(principal.subject())
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?
            .into_iter()
            .map(registration)
            .collect()
    }
}
