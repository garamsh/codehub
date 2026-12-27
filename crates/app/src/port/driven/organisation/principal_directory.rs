//! The principal directory: which principal each verified identity is linked to (ADR 0091).

use std::fmt;

use crate::domain::organisation::principal::{Identity, PrincipalId};

/// Keeps the principals and the identities linked to each. An identity is linked to at most one
/// principal, and a principal is never removed.
#[async_trait::async_trait]
pub trait PrincipalDirectory: Send + Sync {
    /// The principal `identity` is linked to. Where it is linked to none, a principal named `new`
    /// is kept with `identity` as its one linked identity, and `new` is answered; of callers
    /// resolving the same identity at once, every one is answered the same principal.
    ///
    /// # Errors
    ///
    /// [`PrincipalDirectoryError::Backend`] where the directory fails.
    async fn resolve(
        &self,
        identity: &Identity,
        new: PrincipalId,
    ) -> Result<PrincipalId, PrincipalDirectoryError>;

    /// The principal `identity` is linked to; `None` where it is linked to none, and no principal
    /// is kept for it.
    ///
    /// # Errors
    ///
    /// [`PrincipalDirectoryError::Backend`] where the directory fails.
    async fn find(
        &self,
        identity: &Identity,
    ) -> Result<Option<PrincipalId>, PrincipalDirectoryError>;

    /// Links `identity` to `principal`, after the identities linked to it already. Linking an
    /// identity to the principal it is linked to changes nothing.
    ///
    /// # Errors
    ///
    /// [`PrincipalDirectoryError::UnknownPrincipal`] where the directory keeps no principal
    /// `principal`, [`PrincipalDirectoryError::LinkedElsewhere`] where `identity` is linked to
    /// another principal, and [`PrincipalDirectoryError::Backend`] where the directory fails.
    async fn link(
        &self,
        principal: PrincipalId,
        identity: &Identity,
    ) -> Result<(), PrincipalDirectoryError>;

    /// The identities linked to `principal`, in the order they were linked; empty where the
    /// directory keeps no principal `principal`.
    ///
    /// # Errors
    ///
    /// [`PrincipalDirectoryError::Backend`] where the directory fails.
    async fn identities(
        &self,
        principal: PrincipalId,
    ) -> Result<Vec<Identity>, PrincipalDirectoryError>;

    /// What [`PrincipalDirectory::identities`] answers for each of `principals`, in the order
    /// given, asked at once.
    ///
    /// # Errors
    ///
    /// [`PrincipalDirectoryError::Backend`] where the directory fails.
    async fn identities_among(
        &self,
        principals: &[PrincipalId],
    ) -> Result<Vec<Vec<Identity>>, PrincipalDirectoryError>;
}

/// Why the principal directory refused or did not answer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PrincipalDirectoryError {
    /// The directory keeps no principal with this id.
    UnknownPrincipal(PrincipalId),
    /// The identity is linked to this other principal.
    LinkedElsewhere(PrincipalId),
    /// The directory failed; carries a description.
    Backend(String),
}

impl fmt::Display for PrincipalDirectoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownPrincipal(principal) => write!(f, "no principal {principal}"),
            Self::LinkedElsewhere(principal) => {
                write!(f, "the identity is linked to principal {principal}")
            }
            Self::Backend(description) => {
                write!(f, "the principal directory failed: {description}")
            }
        }
    }
}

impl std::error::Error for PrincipalDirectoryError {}
