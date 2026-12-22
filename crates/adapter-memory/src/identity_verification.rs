use std::collections::BTreeMap;
use std::sync::Mutex;

use app::domain::access::actor::Act;
use app::domain::access::credential::Credential;
use app::domain::access::principal::Identity;
use app::port::driven::access::identity_verification::{
    IdentityError, IdentityVerification, Verified,
};

use crate::lock;

/// Identity verification over a fixed set of credentials, each registered with the identity it
/// was issued for and the party acting for that identity, where one does: a test issuer of bot
/// tokens as well as of the owner's own (ADR 0101).
#[derive(Default)]
pub struct MemoryIdentityVerification {
    identities: Mutex<BTreeMap<String, Verified>>,
}

impl MemoryIdentityVerification {
    /// Makes `credential` identify `identity`, with no party acting for it.
    pub fn register(&self, credential: &Credential, identity: Identity) {
        lock(&self.identities).insert(
            credential.as_str().to_owned(),
            Verified::identity(identity),
        );
    }

    /// Makes `credential` identify `identity`, with `act` naming the party acting for it: a bot's
    /// token whose `sub` is its owner (ADR 0100).
    pub fn register_acting(&self, credential: &Credential, identity: Identity, act: Act) {
        lock(&self.identities).insert(
            credential.as_str().to_owned(),
            Verified {
                identity,
                act: Some(act),
            },
        );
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
