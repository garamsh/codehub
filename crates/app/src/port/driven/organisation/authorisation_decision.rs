//! The authorisation decision: whether a principal may take an action on a resource. The
//! application enforces the answer and evaluates no policy (ADR 0006, ADR 0021).

use std::fmt;
use std::time::Duration;

use crate::domain::organisation::name::{OrganisationName, RepositoryName};
use crate::domain::organisation::principal::Caller;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::path::Path;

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
    /// Read; asked of a [`Resource::Repository`], a [`Resource::Path`] or a
    /// [`Resource::Contents`].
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

    /// The action's name in the `grn` profile (ADR 0043), which is also the value that names it in
    /// the `scope` of a token with `act`, whichever profile is configured (ADR 0102). The profile
    /// has none for administering members, which external mode never asks (ADR 0030), so no
    /// scope names it and an actor never administers members.
    #[must_use]
    pub const fn scope_name(self) -> Option<&'static str> {
        Some(match self {
            Self::CreateOrganisation => "codehub:org.use",
            Self::CreateRepository => "codehub:repo.create",
            Self::AdministerRunners => "codehub:runner.administer",
            Self::Read => "codehub:repo.read",
            Self::Write => "codehub:repo.write",
            Self::Run => "codehub:repo.run",
            Self::ImagePull => "codehub:repo.image_pull",
            Self::ImagePush => "codehub:repo.image_push",
            Self::DeleteOrganisation => "codehub:org.delete",
            Self::DeleteRepository => "codehub:repo.delete",
            Self::Release => "codehub:repo.release",
            Self::Propose => "codehub:repo.propose",
            Self::Secrets => "codehub:repo.secrets",
            Self::AdministerMembers => return None,
        })
    }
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
    /// Every path of a repository, whether or not a file is there now: what the empty prefix
    /// covers. Only `read` is asked of it (ADR 0123).
    Contents {
        /// The organisation holding the repository.
        organisation: OrganisationName,
        /// The repository's name in the organisation, by which an outside decision point knows it.
        name: RepositoryName,
        /// The repository.
        repository: RepositoryId,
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

/// Decides whether an action on a resource is allowed. Every decision is asked for the caller's
/// principal, with the party acting for it as context where one acts (ADR 0102); what the token
/// of such a caller does not delegate is denied before the port is asked
/// (`crate::use_case::organisation`).
#[async_trait::async_trait]
pub trait AuthorisationDecision: Send + Sync {
    /// Whether `subject`'s principal, with its actor where one acts, may take `action` on
    /// `resource`. A pairing the action does not apply to is denied.
    ///
    /// # Errors
    ///
    /// [`AuthorisationError::Backend`] where the decision could not be made; the failure fails
    /// the request as a server error and allows nothing (ADR 0033).
    async fn decide(
        &self,
        subject: &Caller,
        action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError>;

    /// Whether `subject`'s principal, with its actor where one acts, may take `action` on each of
    /// `resources`: one decision per resource, in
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
        subject: &Caller,
        action: Action,
        resources: &[Resource],
    ) -> Result<Vec<Decision>, AuthorisationError> {
        let mut decisions = Vec::with_capacity(resources.len());
        for resource in resources {
            decisions.push(self.decide(subject, action, resource).await?);
        }
        Ok(decisions)
    }

    /// Whether what is decided for a write is codehub's own roles and grants, which the ledger
    /// reads itself as it records a landing. Where it is not, it is an outside's: a landing asks
    /// it, keeps each question with its answer, and lands by none older than a limit
    /// (ADR 0115, ADR 0117).
    fn decides_by_grants(&self) -> bool {
        false
    }
}

/// How long an outside's answer is used for moving a ref, from when it was asked, where the
/// operator sets nothing else (ADR 0117).
pub const OUTSIDE_LIMIT: Duration = Duration::from_secs(60);

/// The longest an operator may set in place of [`OUTSIDE_LIMIT`] (ADR 0117).
pub const MAX_OUTSIDE_LIMIT: Duration = Duration::from_mins(5);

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
