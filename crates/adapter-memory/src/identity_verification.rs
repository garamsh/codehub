use std::collections::BTreeMap;
use std::sync::Mutex;

use app::domain::organisation::actor::Act;
use app::domain::organisation::credential::Credential;
use app::domain::organisation::delegation::{Delegation, Scope};
use app::domain::organisation::principal::Identity;
use app::port::driven::organisation::authorisation_decision::Action;
use app::port::driven::organisation::identity_verification::{
    IdentityError, IdentityVerification, Verified,
};

use crate::lock;

/// Identity verification over a fixed set of credentials, each registered with the identity it
/// was issued for, the party acting for that identity, where one does, and the key it is bound
/// to, where it is: a test issuer of bot tokens as well as of the owner's own (ADR 0101). What it
/// answers is what was registered; the checks ADR 0102 makes of a token's terms are the real
/// verifiers'.
#[derive(Default)]
pub struct MemoryIdentityVerification {
    identities: Mutex<BTreeMap<String, Verified>>,
}

impl MemoryIdentityVerification {
    /// Makes `credential` identify `identity`, with no party acting for it.
    pub fn register(&self, credential: &Credential, identity: Identity) {
        lock(&self.identities).insert(credential.as_str().to_owned(), Verified::identity(identity));
    }

    /// Makes `credential` identify `identity`, with `act` naming the party acting for it: a bearer
    /// bot's token whose `sub` is its owner (ADR 0100). Where `act` delegates nothing, the token
    /// delegates every action that a scope can name, and never expires.
    pub fn register_acting(&self, credential: &Credential, identity: Identity, act: Act) {
        let act = if act.delegation().is_some() {
            act
        } else {
            let every = Action::ALL
                .iter()
                .filter_map(|action| action.scope_name())
                .collect::<Vec<_>>()
                .join(" ");
            act.delegated(Delegation::new(Scope::parse(&every), u64::MAX))
        };
        self.register_verified(
            credential,
            Verified {
                identity,
                act: Some(act),
                binding: None,
            },
        );
    }

    /// Makes `credential` verify as `verified`.
    pub fn register_verified(&self, credential: &Credential, verified: Verified) {
        lock(&self.identities).insert(credential.as_str().to_owned(), verified);
    }
}

#[async_trait::async_trait]
impl IdentityVerification for MemoryIdentityVerification {
    async fn verify(&self, credential: &Credential) -> Result<Verified, IdentityError> {
        lock(&self.identities)
            .get(credential.as_str())
            .cloned()
            .ok_or(IdentityError::Rejected)
    }
}
