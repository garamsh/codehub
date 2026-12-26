//! The authorisation decision: whether a principal may take an action on a resource. The
//! application enforces the answer and evaluates no policy (ADR 0006, ADR 0021).

use std::fmt;

use crate::domain::access::principal::Principal;
use crate::domain::source::path::Path;
use crate::domain::tenancy::name::{OrganisationName, RepositoryName};
use crate::domain::tenancy::repository::RepositoryId;

/// What a principal asks to do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// Create an organisation; asked of an [`Resource::Organisation`].
    CreateOrganisation,
    /// Create a repository; asked of an [`Resource::Organisation`].
    CreateRepository,
    /// Add or remove members and their grants; asked of an [`Resource::Organisation`].
    AdministerMembers,
    /// Register, list and remove runners, and cancel jobs; asked of an [`Resource::Organisation`].
    AdministerRunners,
    /// Read; asked of a [`Resource::Repository`] or a [`Resource::Path`].
    Read,
    /// Write; asked of a [`Resource::Repository`] or a [`Resource::Path`].
    Write,
    /// Run a command on a runner against the caller's workspace (ADR 0051); asked of a
    /// [`Resource::Repository`]. Neither `Read` nor `Write` includes it.
    Run,
    /// Pull images of the repository from the registry (ADR 0053); asked of a
    /// [`Resource::Repository`]. No other action includes it.
    ImagePull,
    /// Push images of the repository to the registry (ADR 0053); asked of a
    /// [`Resource::Repository`]. No other action includes it, `ImagePull` included.
    ImagePush,
    /// Delete the organisation, and undelete it (ADR 0072); asked of an
    /// [`Resource::Organisation`]. No other action includes it.
    DeleteOrganisation,
    /// Delete the repository, and undelete it (ADR 0072); asked of a [`Resource::Repository`]. No
    /// other action includes it.
    DeleteRepository,
    /// Create, move and delete the release refs of the repository (ADR 0074); asked of a
    /// [`Resource::Repository`]. It includes no other action and none includes it.
    Release,
    /// Create, move and delete the proposal refs of the repository, and work in a draft on the
    /// paths the principal may read (ADR 0105); asked of a [`Resource::Repository`]. It includes
    /// no other action and none includes it.
    Propose,
    /// Set, replace, remove and list the job secrets of the repository, whose values no caller
    /// reads back (ADR 0111); asked of a [`Resource::Repository`]. It includes no other action and
    /// none includes it.
    Secrets,
}

impl Action {
    /// Every action.
    pub const ALL: [Self; 13] = [
        Self::CreateOrganisation,
        Self::CreateRepository,
        Self::AdministerMembers,
        Self::AdministerRunners,
        Self::Read,
        Self::Write,
        Self::Run,
        Self::ImagePull,
        Self::ImagePush,
        Self::DeleteOrganisation,
        Self::DeleteRepository,
        Self::Release,
        Self::Propose,
    ];
}

/// What the action is on.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Resource {
    /// An organisation.
    Organisation(OrganisationName),
    /// A repository, as a whole.
    Repository {
        /// The organisation holding it.
        organisation: OrganisationName,
        /// The repository's name in the organisation, by which an outside decision point knows it.
        name: RepositoryName,
        /// The repository.
        repository: RepositoryId,
    },
    /// A path in a repository.
    Path {
        /// The organisation holding the repository.
        organisation: OrganisationName,
        /// The repository's name in the organisation, by which an outside decision point knows it.
        name: RepositoryName,
        /// The repository.
        repository: RepositoryId,
        /// The path in it.
        path: Path,
    },
}

/// The answer to a decision request.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Decision {
    /// The principal may.
    Allow,
    /// The principal may not.
    Deny,
}

/// Decides whether an action on a resource is allowed.
#[async_trait::async_trait]
pub trait AuthorisationDecision: Send + Sync {
    /// Whether `subject` may take `action` on `resource`. A pairing the action does not apply to
    /// is denied.
    ///
    /// # Errors
    ///
    /// [`AuthorisationError::Backend`] where the decision could not be made; the failure fails
    /// the request as a server error and allows nothing (ADR 0033).
    async fn decide(
        &self,
        subject: &Principal,
        action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError>;

    /// Whether `subject` may take `action` on each of `resources`: one decision per resource, in
    /// the order given, a resource given twice decided twice, and none for no resources. The
    /// provided body decides each resource in turn; an adapter whose decision point decides many
    /// at once overrides it (ADR 0038).
    ///
    /// # Errors
    ///
    /// [`AuthorisationError::Backend`] where the decisions could not be made, as for
    /// [`AuthorisationDecision::decide`]; no decision is returned then.
    async fn decide_all(
        &self,
        subject: &Principal,
        action: Action,
        resources: &[Resource],
    ) -> Result<Vec<Decision>, AuthorisationError> {
        let mut decisions = Vec::with_capacity(resources.len());
        for resource in resources {
            decisions.push(self.decide(subject, action, resource).await?);
        }
        Ok(decisions)
    }
}

/// Why no decision was made.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum AuthorisationError {
    /// The decision point failed; carries a description.
    Backend(String),
}

impl fmt::Display for AuthorisationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(description) => write!(f, "authorisation failed: {description}"),
        }
    }
}

impl std::error::Error for AuthorisationError {}
