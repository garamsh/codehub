use app::domain::organisation::name::{OrganisationName, TeamName};
use app::domain::organisation::principal::PrincipalId;
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::organisation::membership::{Grant, Membership, MembershipError, Role};
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// Membership in PostgreSQL.
pub struct PostgresMembership {
    pool: PgPool,
    statements: Statements,
}

impl PostgresMembership {
    /// Membership over `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }
}

fn backend(error: impl ToString) -> MembershipError {
    MembershipError::Backend(error.to_string())
}

fn repository_column(grant: &Grant) -> Result<i64, MembershipError> {
    conversion::repository_column(grant.repository).map_err(MembershipError::Backend)
}

/// Whether `error` is the violation of the foreign key `constraint`.
fn violates(error: &sqlx::Error, constraint: &str) -> bool {
    error.as_database_error().is_some_and(|error| {
        error.is_foreign_key_violation() && error.constraint() == Some(constraint)
    })
}

impl PostgresMembership {
    /// Whether `organisation` has the team `team`.
    async fn team_exists(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
    ) -> Result<bool, MembershipError> {
        self.statements
            .query_scalar::<bool>(
                "select exists (select 1 from teams where organisation = $1 and name = $2)",
            )
            .bind(organisation.as_str())
            .bind(team.as_str())
            .fetch_one(&self.pool)
            .await
            .map_err(backend)
    }

    /// Fails with [`MembershipError::NoSuchTeam`] where `organisation` has no team `team`.
    async fn require_team(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
    ) -> Result<(), MembershipError> {
        if self.team_exists(organisation, team).await? {
            Ok(())
        } else {
            Err(MembershipError::NoSuchTeam(team.clone()))
        }
    }
}

#[async_trait::async_trait]
impl Membership for PostgresMembership {
    async fn grant_role(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
        role: Role,
    ) -> Result<(), MembershipError> {
        self.statements
            .query(
                "insert into members (organisation, principal, role) values ($1, $2::uuid, $3) \
             on conflict (organisation, principal) do update set role = excluded.role",
            )
            .bind(organisation.as_str())
            .bind(conversion::principal_column(principal))
            .bind(conversion::role_column(role))
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn revoke_role(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
    ) -> Result<(), MembershipError> {
        let removed = self
            .statements
            .query("delete from members where organisation = $1 and principal = $2::uuid")
            .bind(organisation.as_str())
            .bind(conversion::principal_column(principal))
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        if removed == 0 {
            return Err(MembershipError::NotAMember(principal));
        }
        Ok(())
    }

    async fn add_grant(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
        grant: Grant,
    ) -> Result<(), MembershipError> {
        // The grant is written only for a member; the select reports whether there was one. A
        // member removed meanwhile fails the foreign key to its row instead.
        let member = self
            .statements
            .query_scalar::<bool>(
                "with member as ( \
                 select 1 from members where organisation = $1 and principal = $2::uuid \
             ), inserted as ( \
                 insert into grants (organisation, principal, repository, prefix, access) \
                 select $1, $2::uuid, $3, $4, $5 from member on conflict do nothing \
             ) \
             select exists (select 1 from member)",
            )
            .bind(organisation.as_str())
            .bind(conversion::principal_column(principal))
            .bind(repository_column(&grant)?)
            .bind(conversion::prefix_column(&grant.prefix))
            .bind(conversion::access_column(grant.access))
            .fetch_one(&self.pool)
            .await
            .map_err(|error| {
                if violates(&error, "grants_member") {
                    MembershipError::NotAMember(principal)
                } else {
                    backend(error)
                }
            })?;
        if !member {
            return Err(MembershipError::NotAMember(principal));
        }
        Ok(())
    }

    async fn remove_grant(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
        grant: &Grant,
    ) -> Result<(), MembershipError> {
        // The delete runs whether or not the member exists; the select reports which.
        let member = self
            .statements
            .query_scalar::<bool>(
                "with removed as ( \
                 delete from grants \
                 where organisation = $1 and principal = $2::uuid \
                 and repository = $3 and prefix = $4 and access = $5 \
             ) \
             select exists ( \
                 select 1 from members where organisation = $1 and principal = $2::uuid \
             )",
            )
            .bind(organisation.as_str())
            .bind(conversion::principal_column(principal))
            .bind(repository_column(grant)?)
            .bind(conversion::prefix_column(&grant.prefix))
            .bind(conversion::access_column(grant.access))
            .fetch_one(&self.pool)
            .await
            .map_err(backend)?;
        if !member {
            return Err(MembershipError::NotAMember(principal));
        }
        Ok(())
    }

    async fn create_team(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
    ) -> Result<(), MembershipError> {
        self.statements
            .query(
                "insert into teams (organisation, name) values ($1, $2) \
             on conflict (organisation, name) do nothing",
            )
            .bind(organisation.as_str())
            .bind(team.as_str())
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn delete_team(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
    ) -> Result<(), MembershipError> {
        // Its members' places and its grants go with it, by their foreign keys.
        let removed = self
            .statements
            .query("delete from teams where organisation = $1 and name = $2")
            .bind(organisation.as_str())
            .bind(team.as_str())
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        if removed == 0 {
            return Err(MembershipError::NoSuchTeam(team.clone()));
        }
        Ok(())
    }

    async fn add_team_member(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        principal: PrincipalId,
    ) -> Result<(), MembershipError> {
        // The foreign keys tell a missing team from a principal that is no member.
        self.statements
            .query(
                "insert into team_members (organisation, team, principal) \
             values ($1, $2, $3::uuid) on conflict do nothing",
            )
            .bind(organisation.as_str())
            .bind(team.as_str())
            .bind(conversion::principal_column(principal))
            .execute(&self.pool)
            .await
            .map_err(|error| {
                if violates(&error, "team_members_team") {
                    MembershipError::NoSuchTeam(team.clone())
                } else if violates(&error, "team_members_member") {
                    MembershipError::NotAMember(principal)
                } else {
                    backend(error)
                }
            })?;
        Ok(())
    }

    async fn remove_team_member(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        principal: PrincipalId,
    ) -> Result<(), MembershipError> {
        self.require_team(organisation, team).await?;
        self.statements
            .query(
                "delete from team_members \
             where organisation = $1 and team = $2 and principal = $3::uuid",
            )
            .bind(organisation.as_str())
            .bind(team.as_str())
            .bind(conversion::principal_column(principal))
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn add_team_grant(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        grant: Grant,
    ) -> Result<(), MembershipError> {
        self.statements
            .query(
                "insert into team_grants (organisation, team, repository, prefix, access) \
             values ($1, $2, $3, $4, $5) on conflict do nothing",
            )
            .bind(organisation.as_str())
            .bind(team.as_str())
            .bind(repository_column(&grant)?)
            .bind(conversion::prefix_column(&grant.prefix))
            .bind(conversion::access_column(grant.access))
            .execute(&self.pool)
            .await
            .map_err(|error| {
                if violates(&error, "team_grants_team") {
                    MembershipError::NoSuchTeam(team.clone())
                } else {
                    backend(error)
                }
            })?;
        Ok(())
    }

    async fn remove_team_grant(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        grant: &Grant,
    ) -> Result<(), MembershipError> {
        self.require_team(organisation, team).await?;
        self.statements
            .query(
                "delete from team_grants where organisation = $1 and team = $2 \
             and repository = $3 and prefix = $4 and access = $5",
            )
            .bind(organisation.as_str())
            .bind(team.as_str())
            .bind(repository_column(grant)?)
            .bind(conversion::prefix_column(&grant.prefix))
            .bind(conversion::access_column(grant.access))
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn set_public(
        &self,
        repository: RepositoryId,
        public: bool,
    ) -> Result<(), MembershipError> {
        let repository =
            conversion::repository_column(repository).map_err(MembershipError::Backend)?;
        let statement = if public {
            "insert into public_repositories (repository) values ($1) on conflict do nothing"
        } else {
            "delete from public_repositories where repository = $1"
        };
        self.statements
            .query(statement)
            .bind(repository)
            .execute(&self.pool)
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn organisations_of(
        &self,
        principal: PrincipalId,
        after: Option<&OrganisationName>,
        count: usize,
    ) -> Result<Vec<OrganisationName>, MembershipError> {
        let count = i64::try_from(count).map_err(backend)?;
        let found = self
            .statements
            .query_scalar::<String>(
                "select organisation from members where principal = $1::uuid \
                 and ($2::text is null or organisation > $2 collate \"C\") \
                 order by organisation collate \"C\" limit $3",
            )
            .bind(conversion::principal_column(principal))
            .bind(after.map(OrganisationName::as_str))
            .bind(count)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        found
            .into_iter()
            .map(|name| name.parse().map_err(backend))
            .collect()
    }

    async fn public_among(
        &self,
        repositories: &[RepositoryId],
    ) -> Result<Vec<bool>, MembershipError> {
        let ids = repositories
            .iter()
            .map(|repository| conversion::repository_column(*repository))
            .collect::<Result<Vec<i64>, String>>()
            .map_err(MembershipError::Backend)?;
        let public = self
            .statements
            .query_scalar::<i64>(
                "select repository from public_repositories where repository = any($1)",
            )
            .bind(&ids)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        Ok(ids.iter().map(|id| public.contains(id)).collect())
    }
}
