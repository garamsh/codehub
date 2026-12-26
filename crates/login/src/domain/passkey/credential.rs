//! A person's passkey as the login module keeps it: the credential record of WebAuthn Level 3,
//! section 4, "Credential Record", as far as the login module reads it.

use std::fmt;

use crate::domain::passkey::authenticator_data::MAX_CREDENTIAL_ID;
use crate::domain::passkey::public_key::CredentialPublicKey;
use crate::domain::provider::id::Subject;

/// A credential id: 1 to [`MAX_CREDENTIAL_ID`] bytes the authenticator chose.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct CredentialId(Vec<u8>);

/// A credential id that is empty or longer than [`MAX_CREDENTIAL_ID`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct InvalidCredentialId;

impl fmt::Display for InvalidCredentialId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a credential id is 1 to {MAX_CREDENTIAL_ID} bytes")
    }
}

impl std::error::Error for InvalidCredentialId {}

impl TryFrom<Vec<u8>> for CredentialId {
    type Error = InvalidCredentialId;

    fn try_from(bytes: Vec<u8>) -> Result<Self, Self::Error> {
        if bytes.is_empty() || bytes.len() > MAX_CREDENTIAL_ID {
            Err(InvalidCredentialId)
        } else {
            Ok(Self(bytes))
        }
    }
}

impl CredentialId {
    /// The id's bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// A registered passkey.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Credential {
    /// Its id.
    pub id: CredentialId,
    /// The person it signs in, whose subject is its user handle.
    pub subject: Subject,
    /// Its public key.
    pub public_key: CredentialPublicKey,
    /// The signature counter of its last accepted use; 0 where it keeps none.
    pub sign_count: u32,
    /// Whether it was registered as one that may be backed up (flag BE), which it may not change.
    pub backup_eligible: bool,
    /// When it was registered, in seconds since 1970.
    pub created_at: i64,
}
