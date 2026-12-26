//! The members driving port, served by the directory, the authorisation decision and the
//! membership it is given.

use std::sync::Arc;

use crate::domain::organisation::name::{OrganisationName, RepositoryName, TeamName};
use crate::domain::organisation::principal::{Caller, PrincipalId};
use crate::domain::store::path::Prefix;
use crate::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, Resource,
};
use crate::port::driven::organisation::membership::{Access, Grant, Membership, Role};
use crate::port::driven::organisation::principal_directory::PrincipalDirectory;
use crate::port::driven::organisation::repository_directory::RepositoryDirectory;
use crate::port::driving::organisation::members::{Members, MembersError};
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

#[async_trait::async_trait]
impl Members for MembersService {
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
