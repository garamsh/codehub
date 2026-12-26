//! The passkeys' state in a mutex, forgotten with the process.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use login::domain::passkey::ceremony::PendingCeremony;
use login::domain::passkey::credential::{Credential, CredentialId};
use login::domain::provider::id::Subject;
use login::domain::provider::secret::SecretHash;
use login::port::driven::passkey::passkey_store::{PasskeyStore, PasskeyStoreError};

/// A [`PasskeyStore`] in memory.
#[derive(Debug, Default)]
pub struct MemoryPasskeyStore {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    ceremonies: HashMap<SecretHash, PendingCeremony>,
    credentials: HashMap<CredentialId, Credential>,
}

impl MemoryPasskeyStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait::async_trait]
impl PasskeyStore for MemoryPasskeyStore {
    async fn put_ceremony(
        &self,
        ceremony: &PendingCeremony,
        now: i64,
    ) -> Result<(), PasskeyStoreError> {
        let mut state = self.state();
        state.ceremonies.retain(|_, kept| kept.expires_at > now);
        state.ceremonies.insert(ceremony.key, *ceremony);
        Ok(())
    }

    async fn take_ceremony(
        &self,
        key: &SecretHash,
        now: i64,
    ) -> Result<Option<PendingCeremony>, PasskeyStoreError> {
        Ok(self
            .state()
            .ceremonies
            .remove(key)
            .filter(|ceremony| ceremony.expires_at > now))
    }

    async fn credential_ids(
        &self,
        subject: &Subject,
    ) -> Result<Vec<CredentialId>, PasskeyStoreError> {
        Ok(self
            .state()
            .credentials
            .values()
            .filter(|credential| credential.subject == *subject)
            .map(|credential| credential.id.clone())
            .collect())
    }

    async fn put_credential(&self, credential: &Credential) -> Result<bool, PasskeyStoreError> {
        let mut state = self.state();
        if state.credentials.contains_key(&credential.id) {
            return Ok(false);
        }
        state
            .credentials
            .insert(credential.id.clone(), credential.clone());
        Ok(true)
    }

    async fn credential(&self, id: &CredentialId) -> Result<Option<Credential>, PasskeyStoreError> {
        Ok(self.state().credentials.get(id).cloned())
    }

    async fn advance_sign_count(
        &self,
        id: &CredentialId,
        from: u32,
        to: u32,
        backed_up: bool,
    ) -> Result<bool, PasskeyStoreError> {
        let mut state = self.state();
        match state.credentials.get_mut(id) {
            Some(credential) if credential.sign_count == from => {
                credential.sign_count = to;
                credential.backed_up = backed_up;
                Ok(true)
            }
            Some(_) | None => Ok(false),
        }
    }
}
