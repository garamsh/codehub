//! Where people's passkeys and the ceremonies started for them are kept.

use std::fmt;

use crate::domain::passkey::ceremony::PendingCeremony;
use crate::domain::passkey::credential::{Credential, CredentialId};
use crate::domain::provider::id::Subject;
use crate::domain::provider::secret::SecretHash;

/// The passkeys' state.
#[async_trait::async_trait]
pub trait PasskeyStore: Send + Sync {
    /// Keeps `ceremony` under its key, in place of one kept there, and forgets the ceremonies
    /// that expired by `now`.
    ///
    /// # Errors
    ///
    /// [`PasskeyStoreError::Unavailable`] where the store fails.
    async fn put_ceremony(
        &self,
        ceremony: &PendingCeremony,
        now: i64,
    ) -> Result<(), PasskeyStoreError>;

    /// Takes the ceremony kept under `key`: it is forgotten, so that it is finished once, and
    /// answered where it has not expired by `now`.
    ///
    /// # Errors
    ///
    /// [`PasskeyStoreError::Unavailable`] where the store fails.
    async fn take_ceremony(
        &self,
        key: &SecretHash,
        now: i64,
    ) -> Result<Option<PendingCeremony>, PasskeyStoreError>;

    /// The ids of the passkeys of the person named `subject`.
    ///
    /// # Errors
    ///
    /// [`PasskeyStoreError::Unavailable`] where the store fails.
    async fn credential_ids(
        &self,
        subject: &Subject,
    ) -> Result<Vec<CredentialId>, PasskeyStoreError>;

    /// Keeps `credential`; whether it was, which it is not where a passkey of its id is kept, for
    /// any person.
    ///
    /// # Errors
    ///
    /// [`PasskeyStoreError::Unavailable`] where the store fails.
    async fn put_credential(&self, credential: &Credential) -> Result<bool, PasskeyStoreError>;

    /// The passkey of `id`, if kept.
    ///
    /// # Errors
    ///
    /// [`PasskeyStoreError::Unavailable`] where the store fails.
    async fn credential(&self, id: &CredentialId) -> Result<Option<Credential>, PasskeyStoreError>;

    /// Sets the signature counter of the passkey of `id` to `to` where it is still `from`, in one
    /// step, so that of two assertions read beside each other only one is accepted, and with it
    /// whether the passkey is `backed_up` now; whether it was set.
    ///
    /// # Errors
    ///
    /// [`PasskeyStoreError::Unavailable`] where the store fails.
    async fn advance_sign_count(
        &self,
        id: &CredentialId,
        from: u32,
        to: u32,
        backed_up: bool,
    ) -> Result<bool, PasskeyStoreError>;
}

/// Why the store did not do what it was asked.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PasskeyStoreError {
    /// The store failed; carries why.
    Unavailable(String),
}

impl fmt::Display for PasskeyStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(reason) => write!(f, "the passkey store failed: {reason}"),
        }
    }
}

impl std::error::Error for PasskeyStoreError {}
