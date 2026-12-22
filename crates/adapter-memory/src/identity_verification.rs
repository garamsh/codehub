use std::collections::BTreeMap;
use std::sync::Mutex;

use app::domain::access::credential::Credential;
use app::domain::access::principal::Identity;
use app::port::driven::access::identity_verification::{IdentityError, IdentityVerification};

use crate::lock;

/// Identity verification over a fixed set of credentials, each registered with the identity it
/// was issued for.
#[derive(Default)]
pub struct MemoryIdentityVerification {
    identities: Mutex<BTreeMap<String, Identity>>,
}

impl MemoryIdentityVerification {
    /// Makes `credential` identify `identity`.
    pub fn register(&self, credential: &Credential, identity: Identity) {
        lock(&self.identities).insert(credential.as_str().to_owned(), identity);
    }
}

#[async_trait::async_trait]
impl IdentityVerification for MemoryIdentityVerification {
    async fn verify(&self, credential: &Credential) -> Result<Identity, IdentityError> {
        lock(&self.identities)
            .get(credential.as_str())
            .cloned()
            .ok_or(IdentityError::Rejected)
    }
}
