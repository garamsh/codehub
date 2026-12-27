//! Membership: who belongs to an organisation in which role, the teams its members are in, the
//! grants members and teams hold (ADR 0021, ADR 0105), and which repositories are public.

use std::fmt;
use std::str::FromStr;

use crate::domain::organisation::name::{OrganisationName, TeamName};
use crate::domain::organisation::principal::{ChangedBy, PrincipalId};
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::path::Prefix;

/// A principal's role in an organisation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    /// May take every action on the organisation and its repositories.
    Admin,
    /// May take the actions its grants allow.
    Member,
}

/// What a grant allows; `Write` includes `Read`; `Run`, `ImagePull`, `ImagePush`, `Release`,
/// `Propose` and `Secrets` include nothing else.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Access {
    /// Read.
    Read,
    /// Read and write.
    Write,
    /// Run a command on a runner against the caller's workspace (ADR 0051); held for the whole
    /// repository only.
    Run,
    /// Pull the repository's images from the registry (ADR 0053); held for the whole repository
    /// only.
    ImagePull,
    /// Push the repository's images to the registry (ADR 0053); held for the whole repository
    /// only, and not including `ImagePull`.
    ImagePush,
    /// Create, move and delete the repository's release refs (ADR 0074); held for the whole
    /// repository only.
    Release,
    /// Create, move and delete the repository's proposal refs, and work in a draft on the paths
    /// the holder may read (ADR 0105); held for the whole repository only.
    Propose,
    /// Set, replace, remove and list the repository's job secrets, never reading a value back
    /// (ADR 0111); held for the whole repository only.
    Secrets,
}

/// Permission for a member or a team over the paths of one repository under a prefix.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Grant {
    /// The repository the grant is in.
    pub repository: RepositoryId,
    /// The paths it covers.
    pub prefix: Prefix,
    /// What it allows on them.
    pub access: Access,
}

/// Who holds grants in a repository. Principals come before teams, each kind in its own order.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Holder {
    /// A member, by its own grants.
    Principal(PrincipalId),
    /// A team, by the grants every member in it holds.
    Team(TeamName),
}

impl fmt::Display for Holder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Principal(principal) => write!(f, "principal:{principal}"),
            Self::Team(team) => write!(f, "team:{team}"),
        }
    }
}

/// A text that is no [`Holder`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NotAHolder;

impl fmt::Display for NotAHolder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a holder of grants")
    }
}

impl std::error::Error for NotAHolder {}

impl FromStr for Holder {
    type Err = NotAHolder;

    fn from_str(text: &str) -> Result<Self, NotAHolder> {
        match text.split_once(':') {
            Some(("principal", id)) => id.parse().map(Self::Principal).map_err(|_| NotAHolder),
            Some(("team", name)) => name.parse().map(Self::Team).map_err(|_| NotAHolder),
            Some(_) | None => Err(NotAHolder),
        }
    }
}

/// The grants one holder has in a repository.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Held {
    /// Who holds them.
    pub holder: Holder,
    /// Each grant's prefix and what it allows, in no promised order.
    pub grants: Vec<(Prefix, Access)>,
}

/// Holds the roles and grants of each organisation's members, its teams with their members and
/// grants, and which of its repositories are public. A member holds its own grants and those of
/// every team it is in. Each change is numbered, and kept with who made it and when, where the store
/// keeps a history of permissions (ADR 0117).
///
/// Where changes of an organisation's permissions wait for one another, what a change rests on is
/// read again once it no longer waits, and the change is refused where it no longer holds: with
/// [`MembershipError::OrganisationNotFound`] where the organisation was deleted, with
/// [`MembershipError::NotAnAdministrator`] where the party that makes it as an administrator is one
/// no longer, and with [`MembershipError::RepositoryNotFound`] where the repository it is about is
/// gone. This goes for every method that takes a [`ChangedBy`].
#[async_trait::async_trait]
pub trait Membership: Send + Sync {
    /// Makes `principal` a member of `organisation` in `role`, replacing the role it held.
    ///
    /// # Errors
    ///
    /// The store's [`MembershipError`].
    async fn grant_role(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
        role: Role,
        by: &ChangedBy,
    ) -> Result<(), MembershipError>;

    /// Removes `principal` from `organisation`, with every grant it held there and its place in
    /// every team there.
    ///
    /// # Errors
    ///
    /// [`MembershipError::NotAMember`] where `principal` holds no role in `organisation`.
    async fn revoke_role(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
        by: &ChangedBy,
    ) -> Result<(), MembershipError>;

    /// Gives the member `principal` of `organisation` the grant `grant`.
    ///
    /// # Errors
    ///
    /// [`MembershipError::NotAMember`] where `principal` holds no role in `organisation`.
    async fn add_grant(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
        grant: Grant,
        by: &ChangedBy,
    ) -> Result<(), MembershipError>;

    /// Takes the grant `grant` from the member `principal` of `organisation`; a grant not held
    /// is not an error.
    ///
    /// # Errors
    ///
    /// [`MembershipError::NotAMember`] where `principal` holds no role in `organisation`.
    async fn remove_grant(
        &self,
        organisation: &OrganisationName,
        principal: PrincipalId,
        grant: &Grant,
        by: &ChangedBy,
    ) -> Result<(), MembershipError>;

    /// Adds the team `team` to `organisation`, with no member and no grant; a team that exists
    /// is kept as it is.
    ///
    /// # Errors
    ///
    /// The store's [`MembershipError`].
    async fn create_team(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        by: &ChangedBy,
    ) -> Result<(), MembershipError>;

    /// Removes the team `team` from `organisation`, with its members' places in it and its
    /// grants.
    ///
    /// # Errors
    ///
    /// [`MembershipError::NoSuchTeam`] where `organisation` has no team `team`.
    async fn delete_team(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        by: &ChangedBy,
    ) -> Result<(), MembershipError>;

    /// Puts the member `principal` of `organisation` in its team `team`; a principal already in
    /// it is not an error.
    ///
    /// # Errors
    ///
    /// [`MembershipError::NoSuchTeam`] where `organisation` has no team `team`, and
    /// [`MembershipError::NotAMember`] where `principal` holds no role in `organisation`.
    async fn add_team_member(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        principal: PrincipalId,
        by: &ChangedBy,
    ) -> Result<(), MembershipError>;

    /// Takes `principal` out of the team `team` of `organisation`; a principal not in it is not
    /// an error.
    ///
    /// # Errors
    ///
    /// [`MembershipError::NoSuchTeam`] where `organisation` has no team `team`.
    async fn remove_team_member(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        principal: PrincipalId,
        by: &ChangedBy,
    ) -> Result<(), MembershipError>;

    /// Gives the team `team` of `organisation` the grant `grant`, which every member in it then
    /// holds.
    ///
    /// # Errors
    ///
    /// [`MembershipError::NoSuchTeam`] where `organisation` has no team `team`.
    async fn add_team_grant(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        grant: Grant,
        by: &ChangedBy,
    ) -> Result<(), MembershipError>;

    /// Takes the grant `grant` from the team `team` of `organisation`; a grant not held is not
    /// an error.
    ///
    /// # Errors
    ///
    /// [`MembershipError::NoSuchTeam`] where `organisation` has no team `team`.
    async fn remove_team_grant(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        grant: &Grant,
        by: &ChangedBy,
    ) -> Result<(), MembershipError>;

    /// Makes `repository` of `organisation` public, which lets every principal read it, where `public`, and
    /// private again otherwise (ADR 0105).
    ///
    /// # Errors
    ///
    /// The store's [`MembershipError`].
    async fn set_public(
        &self,
        organisation: &OrganisationName,
        repository: RepositoryId,
        public: bool,
        by: &ChangedBy,
    ) -> Result<(), MembershipError>;

    /// At most `count` organisations in which `principal` holds a role, in name order, starting
    /// after the name `after` where it is given.
    ///
    /// # Errors
    ///
    /// The store's [`MembershipError`].
    async fn organisations_of(
        &self,
        principal: PrincipalId,
        after: Option<&OrganisationName>,
        count: usize,
    ) -> Result<Vec<OrganisationName>, MembershipError>;

    /// At most `count` members of `organisation` with their roles, in the order of their ids,
    /// starting after `after` where it is given.
    ///
    /// # Errors
    ///
    /// The store's [`MembershipError`].
    async fn members_of(
        &self,
        organisation: &OrganisationName,
        after: Option<PrincipalId>,
        count: usize,
    ) -> Result<Vec<(PrincipalId, Role)>, MembershipError>;

    /// At most `count` members in the team `team` of `organisation` with their roles in the
    /// organisation, in the order of their ids, starting after `after` where it is given.
    ///
    /// # Errors
    ///
    /// [`MembershipError::NoSuchTeam`] where `organisation` has no team `team`.
    async fn team_members_of(
        &self,
        organisation: &OrganisationName,
        team: &TeamName,
        after: Option<PrincipalId>,
        count: usize,
    ) -> Result<Vec<(PrincipalId, Role)>, MembershipError>;

    /// At most `count` teams of `organisation` with how many members each holds, in name order,
    /// starting after `after` where it is given.
    ///
    /// # Errors
    ///
    /// The store's [`MembershipError`].
    async fn teams_of(
        &self,
        organisation: &OrganisationName,
        after: Option<&TeamName>,
        count: usize,
    ) -> Result<Vec<(TeamName, u64)>, MembershipError>;

    /// How many members each of the teams `teams` of `organisation` holds, in the order given;
    /// none for a team the organisation does not have.
    ///
    /// # Errors
    ///
    /// The store's [`MembershipError`].
    async fn team_sizes(
        &self,
        organisation: &OrganisationName,
        teams: &[TeamName],
    ) -> Result<Vec<u64>, MembershipError>;

    /// At most `count` holders of a grant in `repository` of `organisation`, each with all its
    /// grants there, in the order of [`Holder`], starting after `after` where it is given.
    ///
    /// # Errors
    ///
    /// The store's [`MembershipError`].
    async fn grant_holders(
        &self,
        organisation: &OrganisationName,
        repository: RepositoryId,
        after: Option<&Holder>,
        count: usize,
    ) -> Result<Vec<Held>, MembershipError>;

    /// Whether each of `repositories` is public, in the order given.
    ///
    /// # Errors
    ///
    /// The store's [`MembershipError`].
    async fn public_among(
        &self,
        repositories: &[RepositoryId],
    ) -> Result<Vec<bool>, MembershipError>;
}

/// Why membership refused or did not answer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum MembershipError {
    /// The principal holds no role in the organisation.
    NotAMember(PrincipalId),
    /// The organisation has no team of that name.
    NoSuchTeam(TeamName),
    /// There is no such organisation, or it is deleted.
    OrganisationNotFound(OrganisationName),
    /// The organisation has no such repository, or it is deleted.
    RepositoryNotFound(RepositoryId),
    /// Who made the change as an administrator of the organisation is none.
    NotAnAdministrator,
    /// The store failed; carries a description.
    Backend(String),
}

impl fmt::Display for MembershipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAMember(principal) => write!(f, "{principal} is not a member"),
            Self::NoSuchTeam(team) => write!(f, "there is no team {team}"),
            Self::OrganisationNotFound(organisation) => {
                write!(f, "no organisation {organisation}")
            }
            Self::RepositoryNotFound(repository) => write!(f, "no repository {repository}"),
            Self::NotAnAdministrator => {
                f.write_str("the caller no longer administers the organisation")
            }
            Self::Backend(description) => write!(f, "membership failed: {description}"),
        }
    }
}

impl std::error::Error for MembershipError {}
