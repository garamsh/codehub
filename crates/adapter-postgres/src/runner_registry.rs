use app::domain::name::OrganisationName;
use app::domain::principal::PrincipalId;
use app::domain::runner::{NewRegistration, Registration, RegistrationId};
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

type Row = (i64, String, Option<i64>, String, Vec<String>);

fn registration(row: Row) -> Result<Registration, RunnerRegistryError> {
    let (id, organisation, repository, principal, labels) = row;
    Ok(Registration {
        id: conversion::registration(id).map_err(backend)?,
        registered: NewRegistration {
            organisation: organisation.parse().map_err(backend)?,
            repository: repository
                .map(conversion::repository)
                .transpose()
                .map_err(backend)?,
            principal: conversion::principal(&principal).map_err(backend)?,
            labels: conversion::labels(&labels).map_err(backend)?,
        },
    })
}

#[async_trait::async_trait]
impl RunnerRegistry for PostgresRunnerRegistry {
    async fn register(
        &self,
        registration: NewRegistration,
    ) -> Result<RegistrationId, RunnerRegistryError> {
        let repository = registration
            .repository
            .map(conversion::repository_column)
            .transpose()
            .map_err(backend)?;
        let id = self
            .statements
            .query_scalar::<i64>(
                "insert into runner_registrations (organisation, repository, principal, labels) \
             values ($1, $2, $3::uuid, $4) returning id",
            )
            .bind(registration.organisation.as_str())
            .bind(repository)
            .bind(conversion::principal_column(registration.principal))
            .bind(conversion::labels_column(&registration.labels))
            .fetch_one(&self.pool)
            .await
            .map_err(backend)?;
        conversion::registration(id).map_err(backend)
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
            .query_as::<Row>(
                "select id, organisation, repository, principal::text, labels \
             from runner_registrations where organisation = $1 order by id",
            )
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
        principal: PrincipalId,
    ) -> Result<Vec<Registration>, RunnerRegistryError> {
        self.statements
            .query_as::<Row>(
                "select id, organisation, repository, principal::text, labels \
             from runner_registrations where principal = $1::uuid order by id",
            )
            .bind(conversion::principal_column(principal))
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?
            .into_iter()
            .map(registration)
            .collect()
    }
}
