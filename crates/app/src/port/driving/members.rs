//! Members: who belongs to an organisation, in which role, and what they may reach.

use std::fmt;

use crate::domain::name::{OrganisationName, RepositoryName};
use crate::domain::path::Prefix;
use crate::domain::principal::{Caller, PrincipalId};
use crate::port::driven::membership::{Access, MembershipError, Role};
use crate::port::driven::principal_directory::PrincipalDirectoryError;
use crate::port::driven::repository_directory::DirectoryError;
use crate::port::driving::access::AccessError;

/// What the outside asks of an organisation's members. Each operation needs an admin of the
/// organisation, and each is refused with [`MembersError::ExternallyAdministered`] where members
/// are administered outside codehub.
#[async_trait::async_trait]
pub trait Members: Send + Sync {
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
    /// `image_push` or `release` and `prefix` is not the whole repository.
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
    /// A `run`, `image_pull`, `image_push` or `release` grant names a prefix other than the
    /// whole repository (ADR 0051, 0053, 0074).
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
                    "a run, image_pull, image_push or release grant covers the whole repository, with an empty prefix"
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
