//! A signed-in person's own passkeys: listing, renaming and deleting them (issue #470, lead
//! decision of 2026-12-26). A session is presented as the token its browser holds.

use crate::domain::passkey::credential::{Credential, CredentialId, PasskeyName};
use crate::port::driving::passkey::ceremonies::PasskeyError;

/// The operations on one's own passkeys.
#[async_trait::async_trait]
pub trait OwnPasskeys: Send + Sync {
    /// The passkeys of the person signed in by `session`, the oldest first.
    ///
    /// # Errors
    ///
    /// [`PasskeyError::NotSignedIn`], [`PasskeyError::Store`] or [`PasskeyError::People`].
    async fn list(&self, session: &str, now: i64) -> Result<Vec<Credential>, PasskeyError>;

    /// Calls the passkey `id` of the person signed in by `session` `name`.
    ///
    /// # Errors
    ///
    /// [`PasskeyError::NotSignedIn`], [`PasskeyError::UnknownCredential`] where the person has no
    /// passkey of the id, [`PasskeyError::Store`] or [`PasskeyError::People`].
    async fn rename(
        &self,
        session: &str,
        id: &CredentialId,
        name: &PasskeyName,
        now: i64,
    ) -> Result<(), PasskeyError>;

    /// Deletes the passkey `id` of the person signed in by `session`, and every session signed in
    /// with it, which may be this one.
    ///
    /// # Errors
    ///
    /// [`PasskeyError::NotSignedIn`], [`PasskeyError::NotRecent`],
    /// [`PasskeyError::UnknownCredential`] where the person has no passkey of the id,
    /// [`PasskeyError::LastPasskey`], [`PasskeyError::Store`] or [`PasskeyError::People`].
    async fn delete(&self, session: &str, id: &CredentialId, now: i64) -> Result<(), PasskeyError>;
}
