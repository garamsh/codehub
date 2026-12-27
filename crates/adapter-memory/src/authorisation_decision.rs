use std::sync::{Arc, Mutex};

use app::domain::organisation::name::OrganisationName;
use app::domain::organisation::principal::{Caller, PrincipalId};
use app::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, AuthorisationError, Decision, Resource,
};
use app::port::driven::organisation::membership::{Access, Grant, Role};

use crate::lock;
use crate::membership::Members;

/// The ADR 0021 policy evaluated over the memberships of a [`crate::MemoryMembership`]: an admin
/// may take every action in its organisation; a member's grants, its own and those of the teams it
/// is in, allow `read` and `write` on the paths they cover, and a member holding any grant on a
/// repository may take on it as a whole what that grant allows; `run`, the image actions,
/// `release` and `propose` are asked of a repository only (ADR 0051, 0053, 0074, 0105). Its whole
/// contents are read by an admin and under a grant on the empty prefix alone (ADR 0123). Every
/// principal may read a public repository (ADR 0105).
/// [`MemoryAuthorisationDecision::answer`] fixes the decision for an
/// action ahead of that policy, as an outside decision point that keeps its own entities would.
pub struct MemoryAuthorisationDecision {
    state: Arc<Mutex<Members>>,
    answers: Mutex<Vec<(Action, Decision)>>,
}

impl MemoryAuthorisationDecision {
    pub(crate) const fn new(state: Arc<Mutex<Members>>) -> Self {
        Self {
            state,
            answers: Mutex::new(Vec::new()),
        }
    }

    /// From now on decides `action` as `decision`, on every resource and for every subject,
    /// replacing an answer given before for it.
    pub fn answer(&self, action: Action, decision: Decision) {
        let mut answers = lock(&self.answers);
        answers.retain(|(answered, _)| *answered != action);
        answers.push((action, decision));
    }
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

/// Whether a principal in `role` holding `grants`, its own and its teams', may take `action` on
/// `resource`.
fn permits(role: Role, grants: &[&Grant], action: Action, resource: &Resource) -> bool {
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
        (Role::Member, Resource::Repository { repository, .. }) => grants
            .iter()
            .any(|grant| grant.repository == *repository && covers(grant.access, action)),
        (
            Role::Member,
            Resource::Path {
                repository, path, ..
            },
        ) => {
            !matches!(
                action,
                Action::Run
                    | Action::ImagePull
                    | Action::ImagePush
                    | Action::Release
                    | Action::Propose
                    | Action::Secrets
            ) && grants.iter().any(|grant| {
                grant.repository == *repository
                    && covers(grant.access, action)
                    && grant.prefix.covers(path)
            })
        }
        (Role::Member, Resource::Contents { repository, .. }) => {
            action == Action::Read
                && grants.iter().any(|grant| {
                    grant.repository == *repository
                        && covers(grant.access, action)
                        && grant.prefix.components().is_empty()
                })
        }
    }
}

/// Whether `action` is reading a public repository, which every principal may (ADR 0105).
fn reads_public(members: &Members, action: Action, resource: &Resource) -> bool {
    let repository = match resource {
        Resource::Organisation(_) => return false,
        Resource::Repository { repository, .. }
        | Resource::Path { repository, .. }
        | Resource::Contents { repository, .. } => repository,
    };
    action == Action::Read && members.public.contains(repository)
}

/// Whether `subject` may take `action` on `resource` in `organisation` under what `members` holds.
fn allows(
    members: &Members,
    organisation: &OrganisationName,
    subject: PrincipalId,
    action: Action,
    resource: &Resource,
) -> bool {
    if reads_public(members, action, resource) {
        return true;
    }
    let Some(member) = members.members.get(&(organisation.clone(), subject)) else {
        return false;
    };
    let grants: Vec<&Grant> = member
        .grants
        .iter()
        .chain(
            members
                .teams
                .iter()
                .filter(|((of, _), team)| of == organisation && team.members.contains(&subject))
                .flat_map(|(_, team)| &team.grants),
        )
        .collect();
    permits(member.role, &grants, action, resource)
}

#[async_trait::async_trait]
impl AuthorisationDecision for MemoryAuthorisationDecision {
    async fn decide(
        &self,
        subject: &Caller,
        action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        let answered = lock(&self.answers)
            .iter()
            .find(|(answered, _)| *answered == action)
            .map(|(_, decision)| *decision);
        if let Some(decision) = answered {
            return Ok(decision);
        }
        if action == Action::CreateOrganisation {
            return Ok(match resource {
                Resource::Organisation(_) => Decision::Allow,
                Resource::Repository { .. } | Resource::Path { .. } | Resource::Contents { .. } => {
                    Decision::Deny
                }
            });
        }
        let organisation = match resource {
            Resource::Organisation(organisation)
            | Resource::Repository { organisation, .. }
            | Resource::Path { organisation, .. }
            | Resource::Contents { organisation, .. } => organisation,
        };
        let allowed = allows(
            &lock(&self.state),
            organisation,
            subject.principal().id(),
            action,
            resource,
        );
        Ok(if allowed {
            Decision::Allow
        } else {
            Decision::Deny
        })
    }

    /// Not where `write` is answered whatever the grants say, as an outside answers it.
    fn decides_by_grants(&self) -> bool {
        !lock(&self.answers)
            .iter()
            .any(|(answered, _)| *answered == Action::Write)
    }
}
