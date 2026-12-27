use app::domain::organisation::name::{OrganisationName, TeamName};
use app::domain::organisation::principal::{ChangedBy, PrincipalId};
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::organisation::membership::{
    Grant, Held, Holder, Membership, MembershipError, Role,
};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

use crate::conversion;
use crate::database::Database;
use crate::organisation::permission_history::{self, Subject};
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

/// Adds the grant stored as `prefix` and `access` to the last of `held` where that is
/// `holder`'s, and to a new entry otherwise.
fn hold(
    held: &mut Vec<Held>,
    holder: Holder,
    prefix: &[u8],
    access: &str,
) -> Result<(), MembershipError> {
    let grant = (
        conversion::prefix(prefix).map_err(MembershipError::Backend)?,
        conversion::access(access).map_err(MembershipError::Backend)?,
    );
    match held.last_mut() {
        Some(last) if last.holder == holder => last.grants.push(grant),
        Some(_) | None => held.push(Held {
            holder,
            grants: vec![grant],
        }),
    }
    Ok(())
}

/// Whether `error` is the violation of the foreign key `constraint`.
fn violates(error: &sqlx::Error, constraint: &str) -> bool {
    error.as_database_error().is_some_and(|error| {
        error.is_foreign_key_violation() && error.constraint() == Some(constraint)
    })
}

/// The permissions of one organisation being changed, by one party: its transaction, which holds
/// the locks of [`permission_history::begin`].
struct Change<'a> {
    transaction: Transaction<'static, Postgres>,
    statements: Statements,
    organisation: &'a OrganisationName,
    by: &'a ChangedBy,
}

impl Change<'_> {
    fn connection(&mut self) -> &mut PgConnection {
        &mut self.transaction
    }

    /// Fails with [`MembershipError::NotAMember`] where the organisation has no member
    /// `principal`.
    async fn require_member(&mut self, principal: PrincipalId) -> Result<(), MembershipError> {
        let member = self
            .statements
            .query_scalar::<bool>(
                "select exists ( \
                 select 1 from members where organisation = $1 and principal = $2::uuid)",
            )
            .bind(self.organisation.as_str())
            .bind(conversion::principal_column(principal))
            .fetch_one(self.connection())
            .await
            .map_err(backend)?;
        if member {
            Ok(())
        } else {
            Err(MembershipError::NotAMember(principal))
        }
    }

    /// Fails with [`MembershipError::RepositoryNotFound`] where the organisation has no repository
    /// `repository` that is not deleted, and returns its column otherwise.
    async fn require_repository(
        &mut self,
        repository: RepositoryId,
    ) -> Result<i64, MembershipError> {
        let column = conversion::repository_column(repository).map_err(MembershipError::Backend)?;
        let live = self
            .statements
            .query_scalar::<bool>(
                "select exists (select 1 from repositories \
                 where id = $1 and organisation = $2 and deleted_at is null and not hidden)",
            )
            .bind(column)
            .bind(self.organisation.as_str())
            .fetch_one(self.connection())
            .await
            .map_err(backend)?;
        if live {
            Ok(column)
        } else {
            Err(MembershipError::RepositoryNotFound(repository))
        }
    }

    /// Fails with [`MembershipError::NoSuchTeam`] where the organisation has no team `team`.
    async fn require_team(&mut self, team: &TeamName) -> Result<(), MembershipError> {
        let exists = self
            .statements
            .query_scalar::<bool>(
                "select exists (select 1 from teams where organisation = $1 and name = $2)",
            )
            .bind(self.organisation.as_str())
            .bind(team.as_str())
            .fetch_one(self.connection())
            .await
            .map_err(backend)?;
        if exists {
            Ok(())
        } else {
            Err(MembershipError::NoSuchTeam(team.clone()))
        }
    }

    /// Commits the change, which wrote `rows` rows: one that wrote none changed nothing, and is
    /// not recorded.
    async fn commit(
        mut self,
        rows: u64,
        subject: Subject<'_>,
        given: bool,
    ) -> Result<(), MembershipError> {
        if rows > 0 {
            permission_history::record(
                self.statements,
                &mut self.transaction,
                self.organisation,
                self.by,
                subject,
                given,
            )
            .await
            .map_err(backend)?;
        }
        self.transaction.commit().await.map_err(backend)
    }
}

impl PostgresMembership {
    /// Begins a change of `organisation`'s permissions by `by`, refused where the organisation is
    /// not there or `by` may no longer make it.
    async fn change<'a>(
        &self,
        organisation: &'a OrganisationName,
        by: &'a ChangedBy,
    ) -> Result<Change<'a>, MembershipError> {
        let mut transaction = permission_history::begin(&self.pool, self.statements, organisation)
            .await
            .map_err(backend)?;
        let grounds =
            permission_history::grounds(self.statements, &mut transaction, organisation, by)
                .await
                .map_err(backend)?;
        if !grounds.live {
            return Err(MembershipError::OrganisationNotFound(organisation.clone()));
        }
        if !grounds.allowed {
            return Err(MembershipError::NotAnAdministrator);
        }
        Ok(Change {
            transaction,
            statements: self.statements,
            organisation,
            by,
        })
    }
}

#[async_trait::async_trait]
impl Membership for PostgresMembership {
    async fn grant_role(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
        role: Role,
        by: &ChangedBy,
    ) -> Result<(), MembershipError> {
        let mut change = self.change(organisation, by).await?;
        let rows = self
            .statements
            .query(
                "insert into members (organisation, principal, role) values ($1, $2::uuid, $3) \
             on conflict (organisation, principal) do update set role = excluded.role \
             where members.role <> excluded.role",
            )
            .bind(organisation.as_str())
            .bind(conversion::principal_column(principal))
            .bind(conversion::role_column(role))
            .execute(change.connection())
            .await
            .map_err(backend)?
            .rows_affected();
        change
            .commit(rows, Subject::Member(principal, Some(role)), true)
            .await
    }

    async fn revoke_role(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
        by: &ChangedBy,
    ) -> Result<(), MembershipError> {
        let mut change = self.change(organisation, by).await?;
        let rows = self
            .statements
            .query("delete from members where organisation = $1 and principal = $2::uuid")
            .bind(organisation.as_str())
            .bind(conversion::principal_column(principal))
            .execute(change.connection())
            .await
            .map_err(backend)?
            .rows_affected();
        if rows == 0 {
            return Err(MembershipError::NotAMember(principal));
        }
        change
            .commit(rows, Subject::Member(principal, None), false)
            .await
    }

    async fn add_grant(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
        grant: Grant,
        by: &ChangedBy,
    ) -> Result<(), MembershipError> {
        let mut change = self.change(organisation, by).await?;
        let repository = change.require_repository(grant.repository).await?;
        change.require_member(principal).await?;
        let rows = self
            .statements
            .query(
                "insert into grants (organisation, principal, repository, prefix, access) \
             values ($1, $2::uuid, $3, $4, $5) on conflict do nothing",
            )
            .bind(organisation.as_str())
            .bind(conversion::principal_column(principal))
            .bind(repository)
            .bind(conversion::prefix_column(&grant.prefix))
            .bind(conversion::access_column(grant.access))
            .execute(change.connection())
            .await
            .map_err(|error| {
                if violates(&error, "grants_member") {
                    MembershipError::NotAMember(principal)
                } else {
                    backend(error)
                }
            })?
            .rows_affected();
        change
            .commit(rows, Subject::Grant(principal, &grant), true)
            .await
    }

    async fn remove_grant(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
        grant: &Grant,
        by: &ChangedBy,
    ) -> Result<(), MembershipError> {
        let mut change = self.change(organisation, by).await?;
        let repository = change.require_repository(grant.repository).await?;
        change.require_member(principal).await?;
        let rows = self
            .statements
            .query(
                "delete from grants where organisation = $1 and principal = $2::uuid \
             and repository = $3 and prefix = $4 and access = $5",
            )
            .bind(organisation.as_str())
            .bind(conversion::principal_column(principal))
            .bind(repository)
            .bind(conversion::prefix_column(&grant.prefix))
            .bind(conversion::access_column(grant.access))
            .execute(change.connection())
            .await
            .map_err(backend)?
            .rows_affected();
        change
            .commit(rows, Subject::Grant(principal, grant), false)
            .await
    }

    async fn create_team(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        by: &ChangedBy,
    ) -> Result<(), MembershipError> {
        let mut change = self.change(organisation, by).await?;
        let rows = self
            .statements
            .query(
                "insert into teams (organisation, name) values ($1, $2) \
             on conflict (organisation, name) do nothing",
            )
            .bind(organisation.as_str())
            .bind(team.as_str())
            .execute(change.connection())
            .await
            .map_err(backend)?
            .rows_affected();
        change.commit(rows, Subject::Team(team), true).await
    }

    async fn delete_team(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        by: &ChangedBy,
    ) -> Result<(), MembershipError> {
        let mut change = self.change(organisation, by).await?;
        // Its members' places and its grants go with it, by their foreign keys.
        let rows = self
            .statements
            .query("delete from teams where organisation = $1 and name = $2")
            .bind(organisation.as_str())
            .bind(team.as_str())
            .execute(change.connection())
            .await
            .map_err(backend)?
            .rows_affected();
        if rows == 0 {
            return Err(MembershipError::NoSuchTeam(team.clone()));
        }
        change.commit(rows, Subject::Team(team), false).await
    }

    async fn add_team_member(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        principal: PrincipalId,
        by: &ChangedBy,
    ) -> Result<(), MembershipError> {
        let mut change = self.change(organisation, by).await?;
        // The foreign keys tell a missing team from a principal that is no member.
        let rows = self
            .statements
            .query(
                "insert into team_members (organisation, team, principal) \
             values ($1, $2, $3::uuid) on conflict do nothing",
            )
            .bind(organisation.as_str())
            .bind(team.as_str())
            .bind(conversion::principal_column(principal))
            .execute(change.connection())
            .await
            .map_err(|error| {
                if violates(&error, "team_members_team") {
                    MembershipError::NoSuchTeam(team.clone())
                } else if violates(&error, "team_members_member") {
                    MembershipError::NotAMember(principal)
                } else {
                    backend(error)
                }
            })?
            .rows_affected();
        change
            .commit(rows, Subject::TeamMember(team, principal), true)
            .await
    }

    async fn remove_team_member(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        principal: PrincipalId,
        by: &ChangedBy,
    ) -> Result<(), MembershipError> {
        let mut change = self.change(organisation, by).await?;
        change.require_team(team).await?;
        let rows = self
            .statements
            .query(
                "delete from team_members \
             where organisation = $1 and team = $2 and principal = $3::uuid",
            )
            .bind(organisation.as_str())
            .bind(team.as_str())
            .bind(conversion::principal_column(principal))
            .execute(change.connection())
            .await
            .map_err(backend)?
            .rows_affected();
        change
            .commit(rows, Subject::TeamMember(team, principal), false)
            .await
    }

    async fn add_team_grant(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        grant: Grant,
        by: &ChangedBy,
    ) -> Result<(), MembershipError> {
        let mut change = self.change(organisation, by).await?;
        let repository = change.require_repository(grant.repository).await?;
        let rows = self
            .statements
            .query(
                "insert into team_grants (organisation, team, repository, prefix, access) \
             values ($1, $2, $3, $4, $5) on conflict do nothing",
            )
            .bind(organisation.as_str())
            .bind(team.as_str())
            .bind(repository)
            .bind(conversion::prefix_column(&grant.prefix))
            .bind(conversion::access_column(grant.access))
            .execute(change.connection())
            .await
            .map_err(|error| {
                if violates(&error, "team_grants_team") {
                    MembershipError::NoSuchTeam(team.clone())
                } else {
                    backend(error)
                }
            })?
            .rows_affected();
        change
            .commit(rows, Subject::TeamGrant(team, &grant), true)
            .await
    }

    async fn remove_team_grant(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        grant: &Grant,
        by: &ChangedBy,
    ) -> Result<(), MembershipError> {
        let mut change = self.change(organisation, by).await?;
        let repository = change.require_repository(grant.repository).await?;
        change.require_team(team).await?;
        let rows = self
            .statements
            .query(
                "delete from team_grants where organisation = $1 and team = $2 \
             and repository = $3 and prefix = $4 and access = $5",
            )
            .bind(organisation.as_str())
            .bind(team.as_str())
            .bind(repository)
            .bind(conversion::prefix_column(&grant.prefix))
            .bind(conversion::access_column(grant.access))
            .execute(change.connection())
            .await
            .map_err(backend)?
            .rows_affected();
        change
            .commit(rows, Subject::TeamGrant(team, grant), false)
            .await
    }

    async fn set_public(
        &self,
        organisation: &OrganisationName,
        repository: RepositoryId,
        public: bool,
        by: &ChangedBy,
    ) -> Result<(), MembershipError> {
        let mut change = self.change(organisation, by).await?;
        let repository = change.require_repository(repository).await?;
        let statement = if public {
            "insert into public_repositories (repository) values ($1) on conflict do nothing"
        } else {
            "delete from public_repositories where repository = $1"
        };
        let rows = self
            .statements
            .query(statement)
            .bind(repository)
            .execute(change.connection())
            .await
            .map_err(backend)?
            .rows_affected();
        change
            .commit(rows, Subject::Public(repository), public)
            .await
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

    async fn members_of(
        &self,
        organisation: &OrganisationName,
        after: Option<PrincipalId>,
        count: usize,
    ) -> Result<Vec<(PrincipalId, Role)>, MembershipError> {
        let found = self
            .statements
            .query_as::<(String, String)>(
                "select principal::text, role from members where organisation = $1 \
                 and ($2::uuid is null or principal > $2::uuid) \
                 order by members.principal limit $3",
            )
            .bind(organisation.as_str())
            .bind(after.map(conversion::principal_column))
            .bind(i64::try_from(count).map_err(backend)?)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        found
            .into_iter()
            .map(|(principal, role)| {
                Ok((
                    conversion::principal(&principal).map_err(MembershipError::Backend)?,
                    conversion::role(&role).map_err(MembershipError::Backend)?,
                ))
            })
            .collect()
    }

    async fn team_members_of(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        after: Option<PrincipalId>,
        count: usize,
    ) -> Result<Vec<(PrincipalId, Role)>, MembershipError> {
        // One statement, so that a team deleted meanwhile is not answered as an empty one: a
        // team with nobody to list is one row of nulls, and no team is no row.
        let found = self
            .statements
            .query_as::<(Option<String>, Option<String>)>(
                "select page.principal::text, page.role from teams t left join lateral \
                 (select m.principal, m.role from team_members i join members m \
                 on m.organisation = i.organisation and m.principal = i.principal \
                 where i.organisation = t.organisation and i.team = t.name \
                 and ($3::uuid is null or i.principal > $3::uuid) \
                 order by i.principal limit $4) page on true \
                 where t.organisation = $1 and t.name = $2 order by page.principal",
            )
            .bind(organisation.as_str())
            .bind(team.as_str())
            .bind(after.map(conversion::principal_column))
            .bind(i64::try_from(count).map_err(backend)?)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        if found.is_empty() {
            return Err(MembershipError::NoSuchTeam(team.clone()));
        }
        found
            .into_iter()
            .filter_map(|(principal, role)| principal.zip(role))
            .map(|(principal, role)| {
                Ok((
                    conversion::principal(&principal).map_err(MembershipError::Backend)?,
                    conversion::role(&role).map_err(MembershipError::Backend)?,
                ))
            })
            .collect()
    }

    async fn teams_of(
        &self,
        organisation: &OrganisationName,
        after: Option<&TeamName>,
        count: usize,
    ) -> Result<Vec<(TeamName, u64)>, MembershipError> {
        let found = self
            .statements
            .query_as::<(String, i64)>(
                "select t.name, (select count(*) from team_members m \
                 where m.organisation = t.organisation and m.team = t.name) \
                 from teams t where t.organisation = $1 \
                 and ($2::text is null or t.name > $2 collate \"C\") \
                 order by t.name collate \"C\" limit $3",
            )
            .bind(organisation.as_str())
            .bind(after.map(TeamName::as_str))
            .bind(i64::try_from(count).map_err(backend)?)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        found
            .into_iter()
            .map(|(name, members)| {
                Ok((
                    name.parse().map_err(backend)?,
                    u64::try_from(members).map_err(backend)?,
                ))
            })
            .collect()
    }

    async fn team_sizes(
        &self,
        organisation: &OrganisationName,
        teams: &[TeamName],
    ) -> Result<Vec<u64>, MembershipError> {
        let names: Vec<&str> = teams.iter().map(TeamName::as_str).collect();
        let found = self
            .statements
            .query_as::<(String, i64)>(
                "select team, count(*) from team_members \
                 where organisation = $1 and team = any($2) group by team",
            )
            .bind(organisation.as_str())
            .bind(&names)
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        names
            .iter()
            .map(|name| {
                let members = found.iter().find(|(team, _)| team == name);
                u64::try_from(members.map_or(0, |(_, members)| *members)).map_err(backend)
            })
            .collect()
    }

    async fn grant_holders(
        &self,
        organisation: &OrganisationName,
        repository: RepositoryId,
        after: Option<&Holder>,
        count: usize,
    ) -> Result<Vec<Held>, MembershipError> {
        let column = conversion::repository_column(repository).map_err(MembershipError::Backend)?;
        // Principals come first, so a page that starts after a team holds none of them.
        let (principals_after, teams_after) = match after {
            None => (Some(None), None),
            Some(Holder::Principal(principal)) => (Some(Some(*principal)), None),
            Some(Holder::Team(team)) => (None, Some(team)),
        };
        let mut held: Vec<Held> = Vec::new();
        if let Some(after) = principals_after {
            let rows = self
                .statements
                .query_as::<(String, Vec<u8>, String)>(
                    "select principal::text, prefix, access from grants \
                     where organisation = $1 and repository = $2 and principal in ( \
                     select distinct principal from grants \
                     where organisation = $1 and repository = $2 \
                     and ($3::uuid is null or principal > $3::uuid) \
                     order by principal limit $4) order by principal",
                )
                .bind(organisation.as_str())
                .bind(column)
                .bind(after.map(conversion::principal_column))
                .bind(i64::try_from(count).map_err(backend)?)
                .fetch_all(&self.pool)
                .await
                .map_err(backend)?;
            for (principal, prefix, access) in rows {
                let principal =
                    conversion::principal(&principal).map_err(MembershipError::Backend)?;
                hold(&mut held, Holder::Principal(principal), &prefix, &access)?;
            }
        }
        let left = count.saturating_sub(held.len());
        if left > 0 {
            let rows = self
                .statements
                .query_as::<(String, Vec<u8>, String)>(
                    "select team, prefix, access from team_grants \
                     where organisation = $1 and repository = $2 and team in ( \
                     select name from teams t where t.organisation = $1 \
                     and ($3::text is null or t.name > $3 collate \"C\") \
                     and exists (select 1 from team_grants g where g.organisation = $1 \
                     and g.repository = $2 and g.team = t.name) \
                     order by t.name collate \"C\" limit $4) order by team collate \"C\"",
                )
                .bind(organisation.as_str())
                .bind(column)
                .bind(teams_after.map(TeamName::as_str))
                .bind(i64::try_from(left).map_err(backend)?)
                .fetch_all(&self.pool)
                .await
                .map_err(backend)?;
            for (team, prefix, access) in rows {
                let team = team.parse().map_err(backend)?;
                hold(&mut held, Holder::Team(team), &prefix, &access)?;
            }
        }
        Ok(held)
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
