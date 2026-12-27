//! The members driving port, served by the directory, the authorisation decision and the
//! membership it is given.

use std::sync::Arc;

use crate::domain::organisation::listing::{Page, PageRequest};
use crate::domain::organisation::name::{OrganisationName, RepositoryName, TeamName};
use crate::domain::organisation::principal::{Caller, PrincipalId};
use crate::domain::store::path::Prefix;
use crate::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, Resource,
};
use crate::port::driven::organisation::membership::{
    Access, Grant, Held, Holder, Membership, Role,
};
use crate::port::driven::organisation::principal_directory::PrincipalDirectory;
use crate::port::driven::organisation::repository_directory::{
    DirectoryError, RepositoryDirectory,
};
use crate::port::driving::organisation::members::{
    ListedHolder, ListedHolderKind, ListedMember, ListedTeam, Members, MembersError,
};
use crate::use_case::organisation::administration::Administration;
use crate::use_case::organisation::principals::known_principal;
use crate::use_case::organisation::require;

/// The driven ports the members are built over.
pub struct MembersAdapters {
    /// Looks repositories up.
    pub directory: Arc<dyn RepositoryDirectory>,
    /// Says what callers may do.
    pub authorisation: Arc<dyn AuthorisationDecision>,
    /// Keeps members and their grants.
    pub membership: Arc<dyn Membership>,
    /// Keeps the principals a member may be.
    pub principals: Arc<dyn PrincipalDirectory>,
}

/// Members kept in the membership the composition site passes to it, administered by the callers
/// the authorisation decision allows.
pub struct MembersService {
    directory: Arc<dyn RepositoryDirectory>,
    authorisation: Arc<dyn AuthorisationDecision>,
    membership: Arc<dyn Membership>,
    principals: Arc<dyn PrincipalDirectory>,
    administration: Administration,
}

impl MembersService {
    /// Members over `adapters`, where `administration` says whether members are kept here at
    /// all.
    pub fn new(adapters: MembersAdapters, administration: Administration) -> Self {
        let MembersAdapters {
            directory,
            authorisation,
            membership,
            principals,
        } = adapters;
        Self {
            directory,
            authorisation,
            membership,
            principals,
            administration,
        }
    }
}

impl MembersService {
    /// Requires that members are kept here and that `caller` administers them in `organisation`.
    async fn require_admin(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
    ) -> Result<(), MembersError> {
        if self.administration == Administration::External {
            return Err(MembersError::ExternallyAdministered);
        }
        let resource = Resource::Organisation(organisation.clone());
        Ok(require(
            &*self.authorisation,
            caller,
            Action::AdministerMembers,
            &resource,
        )
        .await?)
    }

    /// Requires that `organisation` is not deleted: its members and teams outlast it until it is
    /// purged, and are not listed.
    async fn require_live(&self, organisation: &OrganisationName) -> Result<(), MembersError> {
        let live = self
            .directory
            .live_organisations(std::slice::from_ref(organisation))
            .await?;
        if live.is_empty() {
            return Err(DirectoryError::OrganisationNotFound(organisation.clone()).into());
        }
        Ok(())
    }

    async fn grant(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        prefix: Prefix,
        access: Access,
    ) -> Result<Grant, MembersError> {
        let whole_only = matches!(
            access,
            Access::Run
                | Access::ImagePull
                | Access::ImagePush
                | Access::Release
                | Access::Propose
                | Access::Secrets
        );
        if whole_only && prefix != Prefix::whole() {
            return Err(MembersError::WholeRepositoryGrantOnPrefix);
        }
        Ok(Grant {
            repository: self
                .directory
                .find_repository(organisation, repository)
                .await?,
            prefix,
            access,
        })
    }
}

impl MembersService {
    /// `page` of members and their roles, each with the identities it is verified as.
    async fn listed_members(
        &self,
        page: Page<(PrincipalId, Role), PrincipalId>,
    ) -> Result<Page<ListedMember, PrincipalId>, MembersError> {
        let ids: Vec<PrincipalId> = page.entries.iter().map(|(id, _)| *id).collect();
        let identities = self.principals.identities_among(&ids).await?;
        Ok(Page {
            entries: page
                .entries
                .into_iter()
                .zip(identities)
                .map(|((principal, role), identities)| ListedMember {
                    principal,
                    role,
                    identities,
                })
                .collect(),
            next: page.next,
        })
    }
}

#[async_trait::async_trait]
impl Members for MembersService {
    async fn members(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        page: PageRequest<PrincipalId>,
    ) -> Result<Page<ListedMember, PrincipalId>, MembersError> {
        self.require_admin(caller, organisation).await?;
        self.require_live(organisation).await?;
        let found = self
            .membership
            .members_of(organisation, page.after, page.limit.get() + 1)
            .await?;
        self.listed_members(Page::of(found, page.limit, |(principal, _)| *principal))
            .await
    }

    async fn team_members(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        team: &TeamName,
        page: PageRequest<PrincipalId>,
    ) -> Result<Page<ListedMember, PrincipalId>, MembersError> {
        self.require_admin(caller, organisation).await?;
        self.require_live(organisation).await?;
        let found = self
            .membership
            .team_members_of(organisation, team, page.after, page.limit.get() + 1)
            .await?;
        self.listed_members(Page::of(found, page.limit, |(principal, _)| *principal))
            .await
    }

    async fn teams(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        page: PageRequest<TeamName>,
    ) -> Result<Page<ListedTeam, TeamName>, MembersError> {
        self.require_admin(caller, organisation).await?;
        self.require_live(organisation).await?;
        let found = self
            .membership
            .teams_of(organisation, page.after.as_ref(), page.limit.get() + 1)
            .await?;
        let found = found
            .into_iter()
            .map(|(name, members)| ListedTeam { name, members })
            .collect();
        Ok(Page::of(found, page.limit, |team: &ListedTeam| {
            team.name.clone()
        }))
    }

    async fn grants(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        page: PageRequest<Holder>,
    ) -> Result<Page<ListedHolder, Holder>, MembersError> {
        self.require_admin(caller, organisation).await?;
        let repository = self
            .directory
            .find_repository(organisation, repository)
            .await?;
        let found = self
            .membership
            .grant_holders(
                organisation,
                repository,
                page.after.as_ref(),
                page.limit.get() + 1,
            )
            .await?;
        let page = Page::of(found, page.limit, |held: &Held| held.holder.clone());
        let mut principals = Vec::new();
        let mut teams = Vec::new();
        for held in &page.entries {
            match &held.holder {
                Holder::Principal(principal) => principals.push(*principal),
                Holder::Team(team) => teams.push(team.clone()),
            }
        }
        // Each is answered in the order asked, which is the order the page holds them in.
        let mut identities = self
            .principals
            .identities_among(&principals)
            .await?
            .into_iter();
        let mut sizes = self
            .membership
            .team_sizes(organisation, &teams)
            .await?
            .into_iter();
        let entries = page
            .entries
            .into_iter()
            .map(|Held { holder, mut grants }| {
                grants.sort();
                let holder = match holder {
                    Holder::Principal(principal) => ListedHolderKind::Principal {
                        principal,
                        identities: identities.next().unwrap_or_default(),
                    },
                    Holder::Team(name) => ListedHolderKind::Team(ListedTeam {
                        name,
                        members: sizes.next().unwrap_or_default(),
                    }),
                };
                ListedHolder { holder, grants }
            })
            .collect();
        Ok(Page {
            entries,
            next: page.next,
        })
    }

    async fn add_member(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        principal: PrincipalId,
        role: Role,
    ) -> Result<(), MembersError> {
        self.require_admin(caller, organisation).await?;
        known_principal(&*self.principals, principal).await?;
        Ok(self
            .membership
            .grant_role(organisation, principal, role, &caller.into())
            .await?)
    }

    async fn remove_member(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        principal: PrincipalId,
    ) -> Result<(), MembersError> {
        self.require_admin(caller, organisation).await?;
        Ok(self
            .membership
            .revoke_role(organisation, principal, &caller.into())
            .await?)
    }

    async fn add_grant(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        principal: PrincipalId,
        repository: &RepositoryName,
        prefix: Prefix,
        access: Access,
    ) -> Result<(), MembersError> {
        self.require_admin(caller, organisation).await?;
        let grant = self.grant(organisation, repository, prefix, access).await?;
        Ok(self
            .membership
            .add_grant(organisation, principal, grant, &caller.into())
            .await?)
    }

    async fn remove_grant(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        principal: PrincipalId,
        repository: &RepositoryName,
        prefix: Prefix,
        access: Access,
    ) -> Result<(), MembersError> {
        self.require_admin(caller, organisation).await?;
        let grant = self.grant(organisation, repository, prefix, access).await?;
        Ok(self
            .membership
            .remove_grant(organisation, principal, &grant, &caller.into())
            .await?)
    }

    async fn create_team(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        team: &TeamName,
    ) -> Result<(), MembersError> {
        self.require_admin(caller, organisation).await?;
        Ok(self
            .membership
            .create_team(organisation, team, &caller.into())
            .await?)
    }

    async fn delete_team(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        team: &TeamName,
    ) -> Result<(), MembersError> {
        self.require_admin(caller, organisation).await?;
        Ok(self
            .membership
            .delete_team(organisation, team, &caller.into())
            .await?)
    }

    async fn add_team_member(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        team: &TeamName,
        principal: PrincipalId,
    ) -> Result<(), MembersError> {
        self.require_admin(caller, organisation).await?;
        Ok(self
            .membership
            .add_team_member(organisation, team, principal, &caller.into())
            .await?)
    }

    async fn remove_team_member(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        team: &TeamName,
        principal: PrincipalId,
    ) -> Result<(), MembersError> {
        self.require_admin(caller, organisation).await?;
        Ok(self
            .membership
            .remove_team_member(organisation, team, principal, &caller.into())
            .await?)
    }

    async fn add_team_grant(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        team: &TeamName,
        repository: &RepositoryName,
        prefix: Prefix,
        access: Access,
    ) -> Result<(), MembersError> {
        self.require_admin(caller, organisation).await?;
        let grant = self.grant(organisation, repository, prefix, access).await?;
        Ok(self
            .membership
            .add_team_grant(organisation, team, grant, &caller.into())
            .await?)
    }

    async fn remove_team_grant(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        team: &TeamName,
        repository: &RepositoryName,
        prefix: Prefix,
        access: Access,
    ) -> Result<(), MembersError> {
        self.require_admin(caller, organisation).await?;
        let grant = self.grant(organisation, repository, prefix, access).await?;
        Ok(self
            .membership
            .remove_team_grant(organisation, team, &grant, &caller.into())
            .await?)
    }

    async fn set_public(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        public: bool,
    ) -> Result<(), MembersError> {
        self.require_admin(caller, organisation).await?;
        let repository = self
            .directory
            .find_repository(organisation, repository)
            .await?;
        Ok(self
            .membership
            .set_public(organisation, repository, public, &caller.into())
            .await?)
    }
}
