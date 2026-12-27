use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use app::domain::organisation::name::{OrganisationName, TeamName};
use app::domain::organisation::principal::{ChangedBy, PrincipalId};
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::organisation::membership::{Grant, Membership, MembershipError, Role};

use crate::authorisation_decision::MemoryAuthorisationDecision;
use crate::lock;

/// What a member holds in an organisation.
pub(crate) struct Member {
    pub(crate) role: Role,
    pub(crate) grants: BTreeSet<Grant>,
}

/// A team of an organisation: the members in it and the grants they hold through it.
#[derive(Default)]
pub(crate) struct Team {
    pub(crate) members: BTreeSet<PrincipalId>,
    pub(crate) grants: BTreeSet<Grant>,
}

/// Every organisation's members and teams, and the public repositories; the authorisation
/// decision evaluates it.
#[derive(Default)]
pub(crate) struct Members {
    pub(crate) members: BTreeMap<(OrganisationName, PrincipalId), Member>,
    pub(crate) teams: BTreeMap<(OrganisationName, TeamName), Team>,
    pub(crate) public: BTreeSet<RepositoryId>,
}

/// Membership in memory.
#[derive(Default)]
pub struct MemoryMembership {
    state: Arc<Mutex<Members>>,
}

impl MemoryMembership {
    /// The authorisation decision over the roles and grants this membership holds.
    #[must_use]
    pub fn authorisation_decision(&self) -> MemoryAuthorisationDecision {
        MemoryAuthorisationDecision::new(Arc::clone(&self.state))
    }

    fn with_member<T>(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
        change: impl FnOnce(&mut Member) -> T,
    ) -> Result<T, MembershipError> {
        lock(&self.state)
            .members
            .get_mut(&(organisation.clone(), principal))
            .map(change)
            .ok_or(MembershipError::NotAMember(principal))
    }

    fn with_team<T>(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        change: impl FnOnce(&mut Team) -> T,
    ) -> Result<T, MembershipError> {
        lock(&self.state)
            .teams
            .get_mut(&(organisation.clone(), team.clone()))
            .map(change)
            .ok_or_else(|| MembershipError::NoSuchTeam(team.clone()))
    }
}

#[async_trait::async_trait]
impl Membership for MemoryMembership {
    async fn grant_role(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
        role: Role,
        _: &ChangedBy,
    ) -> Result<(), MembershipError> {
        lock(&self.state)
            .members
            .entry((organisation.clone(), principal))
            .and_modify(|member| member.role = role)
            .or_insert_with(|| Member {
                role,
                grants: BTreeSet::new(),
            });
        Ok(())
    }

    async fn revoke_role(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
        _: &ChangedBy,
    ) -> Result<(), MembershipError> {
        let mut state = lock(&self.state);
        state
            .members
            .remove(&(organisation.clone(), principal))
            .ok_or(MembershipError::NotAMember(principal))?;
        for ((of, _), team) in &mut state.teams {
            if of == organisation {
                team.members.remove(&principal);
            }
        }
        Ok(())
    }

    async fn add_grant(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
        grant: Grant,
        _: &ChangedBy,
    ) -> Result<(), MembershipError> {
        self.with_member(organisation, principal, |member| {
            member.grants.insert(grant);
        })
    }

    async fn remove_grant(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
        grant: &Grant,
        _: &ChangedBy,
    ) -> Result<(), MembershipError> {
        self.with_member(organisation, principal, |member| {
            member.grants.remove(grant);
        })
    }

    async fn create_team(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        _: &ChangedBy,
    ) -> Result<(), MembershipError> {
        lock(&self.state)
            .teams
            .entry((organisation.clone(), team.clone()))
            .or_default();
        Ok(())
    }

    async fn delete_team(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        _: &ChangedBy,
    ) -> Result<(), MembershipError> {
        lock(&self.state)
            .teams
            .remove(&(organisation.clone(), team.clone()))
            .map(drop)
            .ok_or_else(|| MembershipError::NoSuchTeam(team.clone()))
    }

    async fn add_team_member(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        principal: PrincipalId,
        _: &ChangedBy,
    ) -> Result<(), MembershipError> {
        let mut state = lock(&self.state);
        let member = state
            .members
            .contains_key(&(organisation.clone(), principal));
        let held = state
            .teams
            .get_mut(&(organisation.clone(), team.clone()))
            .ok_or_else(|| MembershipError::NoSuchTeam(team.clone()))?;
        if !member {
            return Err(MembershipError::NotAMember(principal));
        }
        held.members.insert(principal);
        Ok(())
    }

    async fn remove_team_member(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        principal: PrincipalId,
        _: &ChangedBy,
    ) -> Result<(), MembershipError> {
        self.with_team(organisation, team, |held| {
            held.members.remove(&principal);
        })
    }

    async fn add_team_grant(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        grant: Grant,
        _: &ChangedBy,
    ) -> Result<(), MembershipError> {
        self.with_team(organisation, team, |held| {
            held.grants.insert(grant);
        })
    }

    async fn remove_team_grant(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        grant: &Grant,
        _: &ChangedBy,
    ) -> Result<(), MembershipError> {
        self.with_team(organisation, team, |held| {
            held.grants.remove(grant);
        })
    }

    async fn set_public(
        &self,
        _: &OrganisationName,
        repository: RepositoryId,
        public: bool,
        _: &ChangedBy,
    ) -> Result<(), MembershipError> {
        let mut state = lock(&self.state);
        if public {
            state.public.insert(repository);
        } else {
            state.public.remove(&repository);
        }
        Ok(())
    }

    async fn organisations_of(
        &self,
        principal: PrincipalId,
        after: Option<&OrganisationName>,
        count: usize,
    ) -> Result<Vec<OrganisationName>, MembershipError> {
        let state = lock(&self.state);
        Ok(state
            .members
            .keys()
            .filter(|(organisation, member)| {
                *member == principal && after.is_none_or(|after| organisation > after)
            })
            .take(count)
            .map(|(organisation, _)| organisation.clone())
            .collect())
    }

    async fn public_among(
        &self,
        repositories: &[RepositoryId],
    ) -> Result<Vec<bool>, MembershipError> {
        let state = lock(&self.state);
        Ok(repositories
            .iter()
            .map(|repository| state.public.contains(repository))
            .collect())
    }
}
