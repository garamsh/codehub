//! Identity token issuance: the signed token a check's job shows a party outside codehub to say
//! which job it is (ADR 0094).

use std::fmt;

use crate::domain::checks::check::CheckId;
use crate::domain::checks::job::JobId;
use crate::domain::organisation::name::{OrganisationName, RepositoryName};
use crate::domain::organisation::repository::RepositoryId;

/// What a check's job's identity token says of it, in the application's terms.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct IdentityClaims {
    /// Who the token is for: the configured audience.
    pub audience: String,
    /// The organisation of the job's repository.
    pub organisation: OrganisationName,
    /// The job's repository.
    pub repository: RepositoryName,
    /// The job's repository's identifier, which no other repository is ever given, so that a
    /// repository made again under a purged one's name is told apart from it (ADR 0122).
    pub repository_id: RepositoryId,
    /// The ref the job's changeset is on.
    pub reference: String,
    /// The job's check.
    pub check: CheckId,
    /// The job.
    pub job: JobId,
    /// Which claim of the job this is, counting from 1.
    pub attempt: u32,
    /// Whether the job's changeset has landed on `main` or its ref is a release ref.
    pub trusted: bool,
    /// When the token is issued, in seconds since 1970-01-01T00:00:00Z.
    pub issued_at: i64,
    /// When it expires, in seconds since 1970-01-01T00:00:00Z.
    pub expires_at: i64,
}

/// Signs a check's job's identity claims into a token.
#[async_trait::async_trait]
pub trait IdentityTokenIssuance: Send + Sync {
    /// The token carrying `claims`, opaque to the application.
    ///
    /// # Errors
    ///
    /// [`IdentityTokenIssuanceError::Backend`] where the token could not be signed.
    async fn issue(&self, claims: &IdentityClaims) -> Result<String, IdentityTokenIssuanceError>;
}

/// Why no identity token was issued.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum IdentityTokenIssuanceError {
    /// The signer failed; carries a description that names no key material.
    Backend(String),
}

impl fmt::Display for IdentityTokenIssuanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(description) => {
                write!(f, "identity token issuance failed: {description}")
            }
        }
    }
}

impl std::error::Error for IdentityTokenIssuanceError {}
