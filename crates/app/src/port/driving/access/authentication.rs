//! Authentication: a presented credential turned into the caller every other operation takes.

use std::fmt;

use crate::domain::access::credential::Presentation;
use crate::domain::access::principal::Caller;
use crate::port::driven::access::identity_verification::IdentityError;
use crate::port::driven::access::principal_directory::PrincipalDirectoryError;

/// What the outside asks to establish who is calling.
#[async_trait::async_trait]
pub trait Authentication: Send + Sync {
    /// The caller `presented` identifies: the principal its credential's verified identity is
    /// linked to, which is a new principal holding nothing where the identity is linked to none
    /// (ADR 0091), once the request has proved the key the credential is bound to (ADR 0102).
    ///
    /// # Errors
    ///
    /// [`AuthenticationError::Identity`] with [`IdentityError::Rejected`] where the credential
    /// does not identify anyone or its binding is not proved, [`AuthenticationError::Principal`]
    /// where the principal directory fails, and [`AuthenticationError::Entropy`] where no new id
    /// could be drawn.
    async fn authenticate(&self, presented: &Presentation) -> Result<Caller, AuthenticationError>;
}

/// Why no caller was established.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum AuthenticationError {
    /// Identity verification refused or failed.
    Identity(IdentityError),
    /// The principal directory refused or failed.
    Principal(PrincipalDirectoryError),
    /// The system's random number generator failed to draw a new principal's id.
    Entropy,
}

impl fmt::Display for AuthenticationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Identity(error) => write!(f, "{error}"),
            Self::Principal(error) => write!(f, "{error}"),
            Self::Entropy => f.write_str("no random bytes for a new principal's id"),
        }
    }
}

impl std::error::Error for AuthenticationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Identity(error) => Some(error),
            Self::Principal(error) => Some(error),
            Self::Entropy => None,
        }
    }
}

impl From<IdentityError> for AuthenticationError {
    fn from(error: IdentityError) -> Self {
        Self::Identity(error)
    }
}

impl From<PrincipalDirectoryError> for AuthenticationError {
    fn from(error: PrincipalDirectoryError) -> Self {
        Self::Principal(error)
    }
}
