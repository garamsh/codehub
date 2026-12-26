//! Identity verification: who a presented credential says the caller is (ADR 0006).

use std::fmt;

use crate::domain::organisation::actor::Act;
use crate::domain::organisation::credential::Credential;
use crate::domain::organisation::delegation::Binding;
use crate::domain::organisation::principal::Identity;

/// What a verified credential says of who is calling: the identity it was issued for, the party
/// acting for that identity where the credential names one, read from its `act` (ADR 0101), and
/// the key it is bound to, read from its `cnf` (ADR 0102).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Verified {
    /// The identity the credential was issued for, whose principal every decision is asked for.
    pub identity: Identity,
    /// The party acting for the identity, with what the credential delegates to it; `None` for a
    /// credential without `act`.
    pub act: Option<Act>,
    /// The key the credential is bound to, which the request must prove it holds; `None` for a
    /// bearer credential.
    pub binding: Option<Binding>,
}

impl Verified {
    /// A bearer credential issued for `identity`, naming no party acting for it.
    #[must_use]
    pub const fn identity(identity: Identity) -> Self {
        Self {
            identity,
            act: None,
            binding: None,
        }
    }
}

/// Turns a credential presented with a request into the identity it was issued for, the party
/// acting for that identity and the key it is bound to. A credential with `act` is refused unless
/// its terms meet ADR 0102's rules: one audience, at most 600 seconds, a scope and a `cnf`
/// ([`crate::domain::organisation::delegation::TokenTerms::delegation`]).
#[async_trait::async_trait]
pub trait IdentityVerification: Send + Sync {
    /// The identity `credential` was issued for, and the party acting for it where the credential
    /// names one.
    ///
    /// # Errors
    ///
    /// [`IdentityError::Rejected`] where the credential does not identify anyone, names a party
    /// acting for its identity in a malformed `act`, carries `act` with terms ADR 0102 refuses,
    /// or carries a `cnf` that names neither a DPoP key nor a certificate.
    async fn verify(&self, credential: &Credential) -> Result<Verified, IdentityError>;
}

/// Why identity verification refused or did not answer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum IdentityError {
    /// The credential is invalid, expired or unknown.
    Rejected,
    /// The verifier failed; carries a description.
    Backend(String),
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rejected => f.write_str("the credential was rejected"),
            Self::Backend(description) => write!(f, "identity verification failed: {description}"),
        }
    }
}

impl std::error::Error for IdentityError {}
