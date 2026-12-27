//! Members: who belongs to an organisation, in which role, in which teams, what they may reach,
//! and which repositories every principal may read.

use std::fmt;

use crate::domain::organisation::listing::{Page, PageRequest};
use crate::domain::organisation::name::{OrganisationName, RepositoryName, TeamName};
use crate::domain::organisation::principal::{Caller, Identity, PrincipalId};
use crate::domain::store::path::Prefix;
use crate::port::driven::organisation::membership::{Access, Holder, MembershipError, Role};
use crate::port::driven::organisation::principal_directory::PrincipalDirectoryError;
use crate::port::driven::organisation::repository_directory::DirectoryError;
use crate::port::driving::organisation::AccessError;

/// A member as a listing shows it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ListedMember {
    /// Its id.
    pub principal: PrincipalId,
    /// Its role in the organisation.
    pub role: Role,
    /// The identities it is verified as.
    pub identities: Vec<Identity>,
}

/// A team as a listing shows it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ListedTeam {
    /// Its name.
    pub name: TeamName,
    /// How many members are in it.
    pub members: u64,
}

/// A holder of grants in a repository, as a listing shows it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ListedHolder {
    /// Who holds the grants.
    pub holder: ListedHolderKind,
    /// Each grant's prefix and what it allows, in the order of prefix and then access.
    pub grants: Vec<(Prefix, Access)>,
}

/// A member or a team.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ListedHolderKind {
    /// A member.
    Principal {
        /// Its id.
        principal: PrincipalId,
        /// The identities it is verified as.
        identities: Vec<Identity>,
    },
    /// A team.
    Team(ListedTeam),
}

/// What the outside asks of an organisation's members, its teams and the publicity of its
/// repositories. Each operation needs an admin of the organisation, and each is refused with
/// [`MembersError::ExternallyAdministered`] where members are administered outside codehub.
#[async_trait::async_trait]
pub trait Members: Send + Sync {
    /// The members of `organisation` with their roles and identities, a page at a time in the
    /// order of their ids, so that a role changed between two pages moves nobody.
    ///
    /// # Errors
    ///
    /// [`MembersError::Access`] where `caller` is not an admin of `organisation`, and
    /// [`MembersError::Directory`] with [`DirectoryError::OrganisationNotFound`] where it is
    /// deleted.
    async fn members(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        page: PageRequest<PrincipalId>,
    ) -> Result<Page<ListedMember, PrincipalId>, MembersError>;

    /// The teams of `organisation` with how many members each holds, a page at a time in name
    /// order.
    ///
    /// # Errors
    ///
    /// [`MembersError::Access`] where `caller` is not an admin of `organisation`, and
    /// [`MembersError::Directory`] with [`DirectoryError::OrganisationNotFound`] where it is
    /// deleted.
    async fn teams(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        page: PageRequest<TeamName>,
    ) -> Result<Page<ListedTeam, TeamName>, MembersError>;

    /// The members in the team `team` of `organisation` as [`Members::members`] lists them,
    /// with their roles in the organisation.
    ///
    /// # Errors
    ///
    /// [`MembersError::Access`] where `caller` is not an admin of `organisation`,
    /// [`MembersError::Directory`] with [`DirectoryError::OrganisationNotFound`] where it is
    /// deleted, and [`MembersError::Membership`] with [`MembershipError::NoSuchTeam`] where it
    /// has no team `team`.
    async fn team_members(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        team: &TeamName,
        page: PageRequest<PrincipalId>,
    ) -> Result<Page<ListedMember, PrincipalId>, MembersError>;

    /// Who holds a grant in `repository`, each with all its grants there, a page at a time:
    /// members by their ids, then teams by name. An admin holds every action by its role and is
    /// listed only for grants it also holds.
    ///
    /// # Errors
    ///
    /// [`MembersError::Access`] where `caller` is not an admin of `organisation`, and
    /// [`MembersError::Directory`] with [`DirectoryError::RepositoryNotFound`] where the
    /// organisation holds no such repository.
    async fn grants(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        page: PageRequest<Holder>,
    ) -> Result<Page<ListedHolder, Holder>, MembersError>;

    /// Makes `principal` a member of `organisation` in `role`, replacing the role it held.
    ///
    /// # Errors
    ///
    /// [`MembersError::Access`] where `caller` is not an admin of `organisation`, and
    /// [`MembersError::Principals`] with [`PrincipalDirectoryError::UnknownPrincipal`] where no
    /// principal has the id `principal`.
    async fn add_member(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        principal: PrincipalId,
        role: Role,
    ) -> Result<(), MembersError>;

    /// Removes `principal` from `organisation` with its grants.
    ///
    /// # Errors
    ///
    /// [`MembersError::Access`] where `caller` is not an admin of `organisation`, and
    /// [`MembersError::Membership`] with [`MembershipError::NotAMember`] where `principal` is
    /// not a member.
    async fn remove_member(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        principal: PrincipalId,
    ) -> Result<(), MembersError>;

    /// Gives the member `principal` `access` on the paths under `prefix` in `repository`.
    ///
    /// # Errors
    ///
    /// [`MembersError::Access`] where `caller` is not an admin of `organisation`,
    /// [`MembersError::Directory`] with [`DirectoryError::RepositoryNotFound`] where the
    /// organisation holds no such repository, and [`MembersError::Membership`] with
    /// [`MembershipError::NotAMember`] where `principal` is not a member, and
    /// [`MembersError::WholeRepositoryGrantOnPrefix`] where `access` is `run`, `image_pull`,
    /// `image_push`, `release` or `propose` and `prefix` is not the whole repository.
    async fn add_grant(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        principal: PrincipalId,
        repository: &RepositoryName,
        prefix: Prefix,
        access: Access,
    ) -> Result<(), MembersError>;

    /// Takes that grant from the member `principal`; a grant not held is not an error.
    ///
    /// # Errors
    ///
    /// As [`Members::add_grant`].
    async fn remove_grant(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        principal: PrincipalId,
        repository: &RepositoryName,
        prefix: Prefix,
        access: Access,
    ) -> Result<(), MembersError>;

    /// Adds the team `team` to `organisation`, with no member and no grant; a team that exists is
    /// kept as it is (ADR 0105).
    ///
    /// # Errors
    ///
    /// [`MembersError::Access`] where `caller` is not an admin of `organisation`.
    async fn create_team(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        team: &TeamName,
    ) -> Result<(), MembersError>;

    /// Removes the team `team` with its members' places in it and its grants.
    ///
    /// # Errors
    ///
    /// [`MembersError::Access`] where `caller` is not an admin of `organisation`, and
    /// [`MembersError::Membership`] with [`MembershipError::NoSuchTeam`] where there is no such
    /// team.
    async fn delete_team(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        team: &TeamName,
    ) -> Result<(), MembersError>;

    /// Puts the member `principal` in the team `team`, so that it holds the team's grants.
    ///
    /// # Errors
    ///
    /// [`MembersError::Access`] where `caller` is not an admin of `organisation`, and
    /// [`MembersError::Membership`] with [`MembershipError::NoSuchTeam`] where there is no such
    /// team and with [`MembershipError::NotAMember`] where `principal` is not a member.
    async fn add_team_member(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        team: &TeamName,
        principal: PrincipalId,
    ) -> Result<(), MembersError>;

    /// Takes `principal` out of the team `team`; a principal not in it is not an error.
    ///
    /// # Errors
    ///
    /// [`MembersError::Access`] where `caller` is not an admin of `organisation`, and
    /// [`MembersError::Membership`] with [`MembershipError::NoSuchTeam`] where there is no such
    /// team.
    async fn remove_team_member(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        team: &TeamName,
        principal: PrincipalId,
    ) -> Result<(), MembersError>;

    /// Gives the team `team` `access` on the paths under `prefix` in `repository`, which each of
    /// its members then holds.
    ///
    /// # Errors
    ///
    /// As [`Members::add_grant`], with [`MembershipError::NoSuchTeam`] where there is no such team
    /// in place of [`MembershipError::NotAMember`].
    async fn add_team_grant(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        team: &TeamName,
        repository: &RepositoryName,
        prefix: Prefix,
        access: Access,
    ) -> Result<(), MembersError>;

    /// Takes that grant from the team `team`; a grant not held is not an error.
    ///
    /// # Errors
    ///
    /// As [`Members::add_team_grant`].
    async fn remove_team_grant(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        team: &TeamName,
        repository: &RepositoryName,
        prefix: Prefix,
        access: Access,
    ) -> Result<(), MembersError>;

    /// Makes `repository` public, which lets every principal read it, where `public`, and
    /// private again otherwise (ADR 0105).
    ///
    /// # Errors
    ///
    /// [`MembersError::Access`] where `caller` is not an admin of `organisation`, and
    /// [`MembersError::Directory`] with [`DirectoryError::RepositoryNotFound`] where the
    /// organisation holds no such repository.
    async fn set_public(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        public: bool,
    ) -> Result<(), MembersError>;
}

/// Why the members were not changed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum MembersError {
    /// The caller may not administer the organisation's members.
    Access(AccessError),
    /// The repository directory refused or failed.
    Directory(DirectoryError),
    /// Membership refused or failed.
    Membership(MembershipError),
    /// The principal directory refused or failed.
    Principals(PrincipalDirectoryError),
    /// A `run`, `image_pull`, `image_push`, `release` or `propose` grant names a prefix other
    /// than the whole repository (ADR 0051, 0053, 0074, 0105).
    WholeRepositoryGrantOnPrefix,
    /// Members are administered outside codehub, which keeps none.
    ExternallyAdministered,
}

impl fmt::Display for MembersError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Access(error) => write!(f, "{error}"),
            Self::Directory(error) => write!(f, "{error}"),
            Self::Membership(error) => write!(f, "{error}"),
            Self::Principals(error) => write!(f, "{error}"),
            Self::WholeRepositoryGrantOnPrefix => {
                write!(
                    f,
                    "a run, image_pull, image_push, release or propose grant covers the whole repository, with an empty prefix"
                )
            }
            Self::ExternallyAdministered => {
                write!(f, "members are administered outside codehub")
            }
        }
    }
}

impl std::error::Error for MembersError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Access(error) => Some(error),
            Self::Directory(error) => Some(error),
            Self::Membership(error) => Some(error),
            Self::Principals(error) => Some(error),
            Self::WholeRepositoryGrantOnPrefix | Self::ExternallyAdministered => None,
        }
    }
}

impl From<AccessError> for MembersError {
    fn from(error: AccessError) -> Self {
        Self::Access(error)
    }
}

impl From<DirectoryError> for MembersError {
    fn from(error: DirectoryError) -> Self {
        Self::Directory(error)
    }
}

impl From<MembershipError> for MembersError {
    fn from(error: MembershipError) -> Self {
        Self::Membership(error)
    }
}

impl From<PrincipalDirectoryError> for MembersError {
    fn from(error: PrincipalDirectoryError) -> Self {
        Self::Principals(error)
    }
}
