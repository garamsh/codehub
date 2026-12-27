use std::collections::HashMap;

use app::domain::organisation::name::OrganisationName;
use app::domain::organisation::principal::{Caller, Principal};
use app::domain::store::path::Prefix;
use app::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, AuthorisationError, Decision, Resource,
};
use app::port::driven::organisation::membership::{Access, Role};
use sqlx::PgPool;

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The ADR 0021 policy evaluated over the memberships of [`crate::PostgresMembership`]: an admin
/// may take every action in its organisation; a member's grants, its own and those of the teams it
/// is in, allow `read` and `write` on the paths they cover, and a member holding any grant on a
/// repository may take on it as a whole what that grant allows; `run`, the image actions,
/// `release` and `propose` are asked of a repository only (ADR 0051, 0053, 0074, 0105). Its whole
/// contents are read by an admin and under a grant on the empty prefix alone (ADR 0123). Every
/// principal may read a public repository (ADR 0105).
pub struct PostgresAuthorisationDecision {
    pool: PgPool,
    statements: Statements,
}

impl PostgresAuthorisationDecision {
    /// The authorisation decision over `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }
}

fn backend(error: impl ToString) -> AuthorisationError {
    AuthorisationError::Backend(error.to_string())
}

/// Whether a grant of `held` allows `asked`: `write` includes `read`, and every other access allows
/// only its own action (ADR 0021, ADR 0105).
const fn covers(held: Access, asked: Action) -> bool {
    match asked {
        Action::Read => matches!(held, Access::Read | Access::Write),
        Action::Write => matches!(held, Access::Write),
        Action::Propose => matches!(held, Access::Propose),
        Action::Run => matches!(held, Access::Run),
        Action::ImagePull => matches!(held, Access::ImagePull),
        Action::ImagePush => matches!(held, Access::ImagePush),
        Action::Release => matches!(held, Access::Release),
        Action::Secrets => matches!(held, Access::Secrets),
        Action::CreateOrganisation
        | Action::CreateRepository
        | Action::AdministerMembers
        | Action::AdministerRunners
        | Action::DeleteOrganisation
        | Action::DeleteRepository => false,
    }
}

/// The grants a member holds in the repository the resource is in, its own and its teams'.
type Grants = Vec<(Prefix, Access)>;

fn permits(role: Role, grants: &Grants, action: Action, resource: &Resource) -> bool {
    match (role, resource) {
        (Role::Admin, Resource::Organisation(_)) => {
            matches!(
                action,
                Action::CreateRepository
                    | Action::AdministerMembers
                    | Action::AdministerRunners
                    | Action::DeleteOrganisation
            )
        }
        (Role::Admin, Resource::Repository { .. }) => {
            matches!(
                action,
                Action::Read
                    | Action::Write
                    | Action::Run
                    | Action::ImagePull
                    | Action::ImagePush
                    | Action::DeleteRepository
                    | Action::Release
                    | Action::Propose
                    | Action::Secrets
            )
        }
        (Role::Admin, Resource::Path { .. }) => matches!(action, Action::Read | Action::Write),
        (Role::Admin, Resource::Contents { .. }) => action == Action::Read,
        (Role::Member, Resource::Organisation(_)) => false,
        (Role::Member, Resource::Repository { .. }) => {
            grants.iter().any(|(_, access)| covers(*access, action))
        }
        (Role::Member, Resource::Path { path, .. }) => {
            !matches!(
                action,
                Action::Run
                    | Action::ImagePull
                    | Action::ImagePush
                    | Action::Release
                    | Action::Propose
                    | Action::Secrets
            ) && grants
                .iter()
                .any(|(prefix, access)| covers(*access, action) && prefix.covers(path))
        }
        (Role::Member, Resource::Contents { .. }) => {
            action == Action::Read
                && grants.iter().any(|(prefix, access)| {
                    covers(*access, action) && prefix.components().is_empty()
                })
        }
    }
}

/// What a principal holds in one repository, or in none: whether the repository is public, and
/// its role and grants, or nothing for a principal that is no member.
struct Held {
    public: bool,
    member: Option<(Role, Grants)>,
}

/// The organisation a resource is in and, for one in a repository, the repository's stored
/// identifier. An identifier outside the stored range was never assigned, so no grant is on it.
fn scope(resource: &Resource) -> (&OrganisationName, Option<i64>) {
    match resource {
        Resource::Organisation(organisation) => (organisation, None),
        Resource::Repository {
            organisation,
            repository,
            ..
        }
        | Resource::Path {
            organisation,
            repository,
            ..
        }
        | Resource::Contents {
            organisation,
            repository,
            ..
        } => (
            organisation,
            conversion::repository_column(*repository).ok(),
        ),
    }
}

/// The decision on `action` for a resource that is not asked of a member's holdings, if it is one.
const fn unconditional(action: Action, resource: &Resource) -> Option<Decision> {
    if !matches!(action, Action::CreateOrganisation) {
        return None;
    }
    Some(match resource {
        Resource::Organisation(_) => Decision::Allow,
        Resource::Repository { .. } | Resource::Path { .. } | Resource::Contents { .. } => {
            Decision::Deny
        }
    })
}

fn verdict(held: &Held, action: Action, resource: &Resource) -> Decision {
    // Every principal reads a public repository (ADR 0105); an organisation is never public.
    let reads_public =
        held.public && action == Action::Read && !matches!(resource, Resource::Organisation(_));
    if reads_public {
        return Decision::Allow;
    }
    match &held.member {
        Some((role, grants)) if permits(*role, grants, action, resource) => Decision::Allow,
        Some(_) | None => Decision::Deny,
    }
}

/// A row of what a principal holds: the pair it is of, by its place in the question, whether the
/// repository is public, the role, and one grant.
type HeldRow = (i64, bool, Option<String>, Option<Vec<u8>>, Option<String>);

impl PostgresAuthorisationDecision {
    /// For each of `scopes`, an organisation and the stored identifier of a repository in it,
    /// whether the repository is public and the role `subject`, by its id, holds in the
    /// organisation with its grants and its teams' in the repository; in the order of `scopes`,
    /// read in one query however many there are.
    async fn held(
        &self,
        subject: &Principal,
        scopes: &[(&OrganisationName, Option<i64>)],
    ) -> Result<Vec<Held>, AuthorisationError> {
        let organisations: Vec<&str> = scopes.iter().map(|(name, _)| name.as_str()).collect();
        let repositories: Vec<Option<i64>> =
            scopes.iter().map(|(_, repository)| *repository).collect();
        // One statement reads the publicity, the role and the grants from one snapshot. It yields
        // one row at least for each scope: a principal that is no member has a null role, and a
        // member with no grants there yields its role alone, with null grant columns.
        let rows = self
            .statements
            .query_as::<HeldRow>(
                "select k.place, \
                 exists (select 1 from public_repositories p where p.repository = k.repository), \
                 m.role, g.prefix, g.access \
             from unnest($1::text[], $2::bigint[]) with ordinality \
                 as k(organisation, repository, place) \
             left join members m on m.organisation = k.organisation and m.principal = $3::uuid \
             left join lateral ( \
                 select prefix, access from grants \
                 where organisation = m.organisation and principal = m.principal \
                 and repository = k.repository \
                 union all \
                 select tg.prefix, tg.access from team_grants tg \
                 join team_members tm on tm.organisation = tg.organisation and tm.team = tg.team \
                 where tm.organisation = m.organisation and tm.principal = m.principal \
                 and tg.repository = k.repository \
             ) g on true",
            )
            .bind(&organisations)
            .bind(&repositories)
            .bind(conversion::principal_column(subject.id()))
            .fetch_all(&self.pool)
            .await
            .map_err(backend)?;
        let mut held: Vec<Held> = scopes
            .iter()
            .map(|_| Held {
                public: false,
                member: None,
            })
            .collect();
        for (place, public, role, prefix, access) in rows {
            // `with ordinality` counts from one.
            let of = usize::try_from(place - 1)
                .ok()
                .and_then(|index| held.get_mut(index))
                .ok_or_else(|| backend(format!("a row of no scope asked, at {place}")))?;
            of.public = public;
            let Some(role) = role else {
                continue;
            };
            let role = conversion::role(&role).map_err(AuthorisationError::Backend)?;
            let member = of.member.get_or_insert_with(|| (role, Grants::new()));
            if let (Some(prefix), Some(access)) = (prefix, access) {
                member.1.push((
                    conversion::prefix(&prefix).map_err(AuthorisationError::Backend)?,
                    conversion::access(&access).map_err(AuthorisationError::Backend)?,
                ));
            }
        }
        Ok(held)
    }
}

#[async_trait::async_trait]
impl AuthorisationDecision for PostgresAuthorisationDecision {
    async fn decide(
        &self,
        subject: &Caller,
        action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        self.decide_all(subject, action, std::slice::from_ref(resource))
            .await?
            .pop()
            .ok_or_else(|| backend("no decision for a resource"))
    }

    /// Reads what the member holds in every repository the resources are in with one query, so a
    /// batch costs one query however many repositories and paths it carries.
    async fn decide_all(
        &self,
        subject: &Caller,
        action: Action,
        resources: &[Resource],
    ) -> Result<Vec<Decision>, AuthorisationError> {
        let mut places: HashMap<(&str, Option<i64>), usize> = HashMap::new();
        let mut scopes = Vec::new();
        for resource in resources {
            if unconditional(action, resource).is_none() {
                let (organisation, repository) = scope(resource);
                places
                    .entry((organisation.as_str(), repository))
                    .or_insert_with(|| {
                        scopes.push((organisation, repository));
                        scopes.len() - 1
                    });
            }
        }
        let held = if scopes.is_empty() {
            Vec::new()
        } else {
            self.held(subject.principal(), &scopes).await?
        };
        resources
            .iter()
            .map(|resource| {
                if let Some(decision) = unconditional(action, resource) {
                    return Ok(decision);
                }
                let (organisation, repository) = scope(resource);
                places
                    .get(&(organisation.as_str(), repository))
                    .and_then(|place| held.get(*place))
                    .map(|held| verdict(held, action, resource))
                    .ok_or_else(|| backend("nothing read for a resource"))
            })
            .collect()
    }

    fn decides_by_grants(&self) -> bool {
        true
    }
}
