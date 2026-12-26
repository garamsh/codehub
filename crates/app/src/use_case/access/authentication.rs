//! The authentication driving port, served by the identity verification and the principal
//! directory it is given.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::domain::access::actor::Act;
use crate::domain::access::credential::Credential;
use crate::domain::access::principal::{Caller, PRINCIPAL_ID_RANDOM_BYTES, Principal, PrincipalId};
use crate::domain::access::spiffe::{SpiffeId, is_trust_domain_issuer};
use crate::port::driven::access::identity_verification::{
    IdentityError, IdentityVerification, Verified,
};
use crate::port::driven::access::principal_directory::PrincipalDirectory;
use crate::port::driving::access::authentication::{Authentication, AuthenticationError};

/// Authentication by the identity verification the composition site passes to it, resolving
/// each verified identity to its principal in the principal directory (ADR 0091).
#[derive(Clone)]
pub struct AuthenticationService {
    identity: Arc<dyn IdentityVerification>,
    principals: Arc<dyn PrincipalDirectory>,
}

impl AuthenticationService {
    /// Authentication that verifies credentials with `identity` and resolves the identities to
    /// principals in `principals`.
    pub fn new(
        identity: Arc<dyn IdentityVerification>,
        principals: Arc<dyn PrincipalDirectory>,
    ) -> Self {
        Self {
            identity,
            principals,
        }
    }
}

/// A new principal's id, issued now.
///
/// # Errors
///
/// [`AuthenticationError::Entropy`] where the system's random number generator fails.
pub(crate) fn new_principal_id() -> Result<PrincipalId, AuthenticationError> {
    let mut random = [0; PRINCIPAL_ID_RANDOM_BYTES];
    aws_lc_rs::rand::fill(&mut random).map_err(|_| AuthenticationError::Entropy)?;
    // A clock set before 1970 issues ids at the epoch; ids stay unique by their random bits.
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        });
    Ok(PrincipalId::new_v7(millis, random))
}

/// The audit record of a call a party makes for principal `id` (ADR 0101): one log line, inside the
/// span of the call, naming the principal, the actor, the earlier actors outermost first, and the
/// device and the run the token was obtained for. A call without an actor is recorded as before.
fn audit_act(id: PrincipalId, act: &Act) {
    let chain = act.chain_text();
    tracing::info!(
        target: "codehub::audit",
        principal = %id,
        actor.issuer = act.actor().issuer(),
        actor.subject = act.actor().subject(),
        actor.chain = chain.as_str(),
        device = act.device(),
        bot_run = act.run(),
        "a party acts for the principal"
    );
}

#[async_trait::async_trait]
impl Authentication for AuthenticationService {
    async fn authenticate(&self, credential: &Credential) -> Result<Caller, AuthenticationError> {
        let Verified { identity, act } = self.identity.verify(credential).await?;
        if is_trust_domain_issuer(identity.issuer()) {
            return Err(AuthenticationError::Identity(IdentityError::Rejected));
        }
        let id = self
            .principals
            .resolve(&identity, new_principal_id()?)
            .await?;
        if let Some(act) = &act {
            audit_act(id, act);
        }
        Ok(Caller::new(Principal::new(id, identity), act))
    }

    async fn authenticate_workload(&self, id: &SpiffeId) -> Result<Caller, AuthenticationError> {
        let identity = id.identity();
        let principal = self
            .principals
            .find(identity)
            .await?
            .ok_or(AuthenticationError::Identity(IdentityError::Rejected))?;
        Ok(Caller::new(
            Principal::new(principal, identity.clone()),
            None,
        ))
    }
}
