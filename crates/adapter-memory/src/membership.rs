use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use app::domain::organisation::name::{OrganisationName, TeamName};
use app::domain::organisation::principal::{ChangedBy, PrincipalId};
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::organisation::membership::{
    Grant, Held, Holder, Membership, MembershipError, Role,
};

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
    /// How often each organisation's members, teams and grants have changed.
    pub(crate) numbers: BTreeMap<OrganisationName, u64>,
}

impl Members {
    fn changed(&mut self, organisation: &OrganisationName) {
        *self.numbers.entry(organisation.clone()).or_default() += 1;
    }
}

/// Membership in memory.
#[derive(Default)]
pub struct MemoryMembership {
    pub(crate) state: Arc<Mutex<Members>>,
}

impl MemoryMembership {
    /// The authorisation decision over the roles and grants this membership holds.
    #[must_use]
    pub fn authorisation_decision(&self) -> MemoryAuthorisationDecision {
        MemoryAuthorisationDecision::new(Arc::clone(&self.state))
    }

    /// Makes `change` to a member, which says whether it changed anything.
    fn with_member(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
        change: impl FnOnce(&mut Member) -> bool,
    ) -> Result<(), MembershipError> {
        let mut state = lock(&self.state);
        let member = state
            .members
            .get_mut(&(organisation.clone(), principal))
            .ok_or(MembershipError::NotAMember(principal))?;
        if change(member) {
            state.changed(organisation);
        }
        Ok(())
    }

    /// As [`MemoryMembership::with_member`], to a team.
    fn with_team(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        change: impl FnOnce(&mut Team) -> bool,
    ) -> Result<(), MembershipError> {
        let mut state = lock(&self.state);
        let held = state
            .teams
            .get_mut(&(organisation.clone(), team.clone()))
            .ok_or_else(|| MembershipError::NoSuchTeam(team.clone()))?;
        if change(held) {
            state.changed(organisation);
        }
        Ok(())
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
        let mut state = lock(&self.state);
        let key = (organisation.clone(), principal);
        if state.members.get(&key).map(|member| member.role) != Some(role) {
            state
                .members
                .entry(key)
                .and_modify(|member| member.role = role)
                .or_insert_with(|| Member {
                    role,
                    grants: BTreeSet::new(),
                });
            state.changed(organisation);
        }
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
        state.changed(organisation);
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
            member.grants.insert(grant)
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
            member.grants.remove(grant)
        })
    }

    async fn create_team(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        _: &ChangedBy,
    ) -> Result<(), MembershipError> {
        let mut state = lock(&self.state);
        if let Entry::Vacant(place) = state.teams.entry((organisation.clone(), team.clone())) {
            place.insert(Team::default());
            state.changed(organisation);
        }
        Ok(())
    }

    async fn delete_team(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        _: &ChangedBy,
    ) -> Result<(), MembershipError> {
        let mut state = lock(&self.state);
        state
            .teams
            .remove(&(organisation.clone(), team.clone()))
            .ok_or_else(|| MembershipError::NoSuchTeam(team.clone()))?;
        state.changed(organisation);
        Ok(())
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
        if held.members.insert(principal) {
            state.changed(organisation);
        }
        Ok(())
    }

    async fn remove_team_member(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        principal: PrincipalId,
        _: &ChangedBy,
    ) -> Result<(), MembershipError> {
        self.with_team(organisation, team, |held| held.members.remove(&principal))
    }

    async fn add_team_grant(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        grant: Grant,
        _: &ChangedBy,
    ) -> Result<(), MembershipError> {
        self.with_team(organisation, team, |held| held.grants.insert(grant))
    }

    async fn remove_team_grant(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        grant: &Grant,
        _: &ChangedBy,
    ) -> Result<(), MembershipError> {
        self.with_team(organisation, team, |held| held.grants.remove(grant))
    }

    async fn set_public(
        &self,
        organisation: &OrganisationName,
        repository: RepositoryId,
        public: bool,
        _: &ChangedBy,
    ) -> Result<(), MembershipError> {
        let mut state = lock(&self.state);
        let changed = if public {
            state.public.insert(repository)
        } else {
            state.public.remove(&repository)
        };
        if changed {
            state.changed(organisation);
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

    async fn members_of(
        &self,
        organisation: &OrganisationName,
        after: Option<PrincipalId>,
        count: usize,
    ) -> Result<Vec<(PrincipalId, Role)>, MembershipError> {
        let state = lock(&self.state);
        Ok(state
            .members
            .iter()
            .filter(|((of, principal), _)| {
                of == organisation && after.is_none_or(|after| *principal > after)
            })
            .take(count)
            .map(|((_, principal), member)| (*principal, member.role))
            .collect())
    }

    async fn team_members_of(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        after: Option<PrincipalId>,
        count: usize,
    ) -> Result<Vec<(PrincipalId, Role)>, MembershipError> {
        let state = lock(&self.state);
        let held = state
            .teams
            .get(&(organisation.clone(), team.clone()))
            .ok_or_else(|| MembershipError::NoSuchTeam(team.clone()))?;
        Ok(held
            .members
            .iter()
            .filter(|principal| after.is_none_or(|after| **principal > after))
            .filter_map(|principal| {
                let member = state.members.get(&(organisation.clone(), *principal))?;
                Some((*principal, member.role))
            })
            .take(count)
            .collect())
    }

    async fn teams_of(
        &self,
        organisation: &OrganisationName,
        after: Option<&TeamName>,
        count: usize,
    ) -> Result<Vec<(TeamName, u64)>, MembershipError> {
        let state = lock(&self.state);
        Ok(state
            .teams
            .iter()
            .filter(|((of, name), _)| of == organisation && after.is_none_or(|after| name > after))
            .take(count)
            .map(|((_, name), team)| (name.clone(), team.members.len() as u64))
            .collect())
    }

    async fn team_sizes(
        &self,
        organisation: &OrganisationName,
        teams: &[TeamName],
    ) -> Result<Vec<u64>, MembershipError> {
        let state = lock(&self.state);
        Ok(teams
            .iter()
            .map(|name| {
                let team = state.teams.get(&(organisation.clone(), name.clone()));
                team.map_or(0, |team| team.members.len() as u64)
            })
            .collect())
    }

    async fn grant_holders(
        &self,
        organisation: &OrganisationName,
        repository: RepositoryId,
        after: Option<&Holder>,
        count: usize,
    ) -> Result<Vec<Held>, MembershipError> {
        let state = lock(&self.state);
        let members = state
            .members
            .iter()
            .filter(|((of, _), _)| of == organisation)
            .map(|((_, principal), member)| (Holder::Principal(*principal), &member.grants));
        let teams = state
            .teams
            .iter()
            .filter(|((of, _), _)| of == organisation)
            .map(|((_, name), team)| (Holder::Team(name.clone()), &team.grants));
        Ok(members
            .chain(teams)
            .filter(|(holder, _)| after.is_none_or(|after| holder > after))
            .filter_map(|(holder, grants)| {
                let grants: Vec<_> = grants
                    .iter()
                    .filter(|grant| grant.repository == repository)
                    .map(|grant| (grant.prefix.clone(), grant.access))
                    .collect();
                (!grants.is_empty()).then_some(Held { holder, grants })
            })
            .take(count)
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
