use app::domain::name::OrganisationName;
use app::domain::principal::PrincipalId;
use app::port::driven::membership::{Grant, Membership, MembershipError, Role};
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
                let not_a_member = error.as_database_error().is_some_and(|error| {
                    error.is_foreign_key_violation() && error.constraint() == Some("grants_member")
                });
                if not_a_member {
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
}
