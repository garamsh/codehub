//! The passkeys' state in a mutex, forgotten with the process.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use login::domain::passkey::ceremony::PendingCeremony;
use login::domain::passkey::credential::{Credential, CredentialId, PasskeyName};
use login::domain::provider::id::Subject;
use login::domain::provider::secret::SecretHash;
use login::port::driven::passkey::passkey_store::{Deletion, PasskeyStore, PasskeyStoreError};

use crate::MemoryPeopleStore;

/// A [`PasskeyStore`] in memory, which reads recovery codes and ends sessions in the people's
/// [`MemoryPeopleStore`].
#[derive(Debug)]
pub struct MemoryPasskeyStore {
    state: Mutex<State>,
    people: Arc<MemoryPeopleStore>,
}

#[derive(Debug, Default)]
struct State {
    ceremonies: HashMap<SecretHash, PendingCeremony>,
    credentials: HashMap<CredentialId, Credential>,
}

impl MemoryPasskeyStore {
    /// An empty store beside the people's store `people`.
    #[must_use]
    pub fn new(people: Arc<MemoryPeopleStore>) -> Self {
        Self {
            state: Mutex::default(),
            people,
        }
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

    async fn credentials(&self, subject: &Subject) -> Result<Vec<Credential>, PasskeyStoreError> {
        let mut credentials: Vec<Credential> = self
            .state()
            .credentials
            .values()
            .filter(|credential| credential.subject == *subject)
            .cloned()
            .collect();
        credentials
            .sort_by(|a, b| (a.created_at, a.id.as_bytes()).cmp(&(b.created_at, b.id.as_bytes())));
        Ok(credentials)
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

    async fn rename_credential(
        &self,
        subject: &Subject,
        id: &CredentialId,
        name: &PasskeyName,
    ) -> Result<bool, PasskeyStoreError> {
        let mut state = self.state();
        match state.credentials.get_mut(id) {
            Some(credential) if credential.subject == *subject => {
                credential.name = name.clone();
                Ok(true)
            }
            Some(_) | None => Ok(false),
        }
    }

    async fn delete_credential(
        &self,
        subject: &Subject,
        id: &CredentialId,
    ) -> Result<Deletion, PasskeyStoreError> {
        let mut state = self.state();
        let own = |credential: &&Credential| credential.subject == *subject;
        if state.credentials.get(id).filter(own).is_none() {
            return Ok(Deletion::Unknown);
        }
        // Under the passkeys' lock, so that the check, the deletion and the sessions' end are one
        // step.
        let is_last = state.credentials.values().filter(own).count() == 1;
        if !self.people.forget_passkey(subject, id, is_last) {
            return Ok(Deletion::LastWithoutRecoveryCode);
        }
        state.credentials.remove(id);
        Ok(Deletion::Deleted)
    }
}
