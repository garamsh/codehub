//! The authentication driving port, served by the identity verification and the principal
//! directory it is given.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::domain::organisation::actor::Act;
use crate::domain::organisation::credential::{KeyProof, Presentation};
use crate::domain::organisation::delegation::Binding;
use crate::domain::organisation::principal::{
    Caller, PRINCIPAL_ID_RANDOM_BYTES, Principal, PrincipalId,
};
use crate::domain::organisation::spiffe::{SpiffeId, is_trust_domain_issuer};
use crate::port::driven::organisation::identity_verification::{
    IdentityError, IdentityVerification, Verified,
};
use crate::port::driven::organisation::principal_directory::PrincipalDirectory;
use crate::port::driving::organisation::authentication::{Authentication, AuthenticationError};

/// How far a DPoP proof's `iat` may be from now, before or after, in seconds (ADR 0102).
pub const PROOF_WINDOW: u64 = 60;

/// Authentication by the identity verification the composition site passes to it, resolving
/// each verified identity to its principal in the principal directory (ADR 0091), once the request
/// has proved the key its credential is bound to (ADR 0102).
#[derive(Clone)]
pub struct AuthenticationService {
    identity: Arc<dyn IdentityVerification>,
    principals: Arc<dyn PrincipalDirectory>,
    proofs: Arc<Mutex<AcceptedProofs>>,
}

/// The `jti` of each DPoP proof this process accepted, with the last second it could be accepted
/// in; a proof is forgotten once that second is past, since it is refused as stale from then on.
type AcceptedProofs = HashMap<String, u64>;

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
            proofs: Arc::default(),
        }
    }

    /// Whether the request proves the key `binding` names (ADR 0102): a DPoP proof by that key,
    /// issued within [`PROOF_WINDOW`] of `now` and not accepted before, for a key binding; nothing
    /// for a bearer credential, which goes with no proof. A certificate binding is proved by the
    /// client certificate of a connection the server terminates (RFC 8705), and the server
    /// terminates none, so it is never proved.
    fn proves(&self, binding: Option<&Binding>, presented: &Presentation, now: u64) -> bool {
        match (binding, presented.proof()) {
            (None, None) => true,
            (Some(Binding::Key(thumbprint)), Some(proof)) => {
                proof.thumbprint() == thumbprint
                    && proof.issued_at().abs_diff(now) <= PROOF_WINDOW
                    && self.accept_once(proof, now)
            }
            (None, Some(_))
            | (Some(Binding::Key(_)), None)
            | (Some(Binding::Certificate(_)), None | Some(_)) => false,
        }
    }

    /// Accepts `proof` unless its `jti` was accepted before and could still be accepted now.
    fn accept_once(&self, proof: &KeyProof, now: u64) -> bool {
        let mut accepted = self.proofs.lock().unwrap_or_else(PoisonError::into_inner);
        accepted.retain(|_, until| *until >= now);
        if accepted.contains_key(proof.id()) {
            return false;
        }
        accepted.insert(
            proof.id().to_owned(),
            proof.issued_at().saturating_add(PROOF_WINDOW),
        );
        true
    }
}

/// Now, in seconds since the Unix epoch; a clock set before 1970 reads the epoch.
fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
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
    async fn authenticate(&self, presented: &Presentation) -> Result<Caller, AuthenticationError> {
        let Verified {
            identity,
            act,
            binding,
        } = self.identity.verify(presented.credential()).await?;
        if is_trust_domain_issuer(identity.issuer()) {
            return Err(AuthenticationError::Identity(IdentityError::Rejected));
        }
        if !self.proves(binding.as_ref(), presented, unix_now()) {
            return Err(IdentityError::Rejected.into());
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
