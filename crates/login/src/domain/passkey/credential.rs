//! A person's passkey as the login module keeps it: the credential record of WebAuthn Level 3,
//! section 4, "Credential Record", as far as the login module reads it.

use std::fmt;
use std::str::FromStr;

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

/// The most transports a passkey keeps.
pub const MAX_TRANSPORTS: usize = 16;

/// The most bytes one transport holds.
pub const MAX_TRANSPORT_BYTES: usize = 32;

/// The transports the browser reported a passkey's authenticator reaches it by, from
/// `getTransports()` (WebAuthn Level 3, section 5.2.1.2), in its order: at most
/// [`MAX_TRANSPORTS`] of at most [`MAX_TRANSPORT_BYTES`] bytes each. A value the login module does
/// not know is kept as it came, since later browsers report transports named after it.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Transports(Vec<String>);

/// Transports that are too many or of which one is too long.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct InvalidTransports;

impl fmt::Display for InvalidTransports {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "a passkey keeps at most {MAX_TRANSPORTS} transports of at most \
             {MAX_TRANSPORT_BYTES} bytes each"
        )
    }
}

impl std::error::Error for InvalidTransports {}

impl TryFrom<Vec<String>> for Transports {
    type Error = InvalidTransports;

    fn try_from(transports: Vec<String>) -> Result<Self, Self::Error> {
        let fits = transports.len() <= MAX_TRANSPORTS
            && transports
                .iter()
                .all(|transport| transport.len() <= MAX_TRANSPORT_BYTES);
        if fits {
            Ok(Self(transports))
        } else {
            Err(InvalidTransports)
        }
    }
}

impl Transports {
    /// The transports, in the browser's order.
    #[must_use]
    pub fn as_slice(&self) -> &[String] {
        &self.0
    }
}

/// The most characters a passkey's name holds.
pub const PASSKEY_NAME_MAX_CHARS: usize = 100;

/// What a person calls one of their passkeys, so that they tell their passkeys apart: up to
/// [`PASSKEY_NAME_MAX_CHARS`] characters, none of them a control character, with no white space at
/// either end. It may be empty, where they gave none.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct PasskeyName(String);

impl PasskeyName {
    /// The name as it was given.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for PasskeyName {
    type Err = InvalidPasskeyName;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let fits = text.chars().count() <= PASSKEY_NAME_MAX_CHARS
            && text.trim() == text
            && !text.chars().any(char::is_control);
        if fits {
            Ok(Self(text.to_owned()))
        } else {
            Err(InvalidPasskeyName)
        }
    }
}

/// A name that [`PasskeyName`] refuses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct InvalidPasskeyName;

impl fmt::Display for InvalidPasskeyName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "a passkey's name is up to {PASSKEY_NAME_MAX_CHARS} characters, none of them a \
             control character, with no white space at either end"
        )
    }
}

impl std::error::Error for InvalidPasskeyName {}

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
    /// Whether it was backed up (flag BS) at its last accepted use, or at its registration.
    pub backed_up: bool,
    /// The AAGUID its authenticator reported at registration, all zeros where it reported none.
    /// Attestation `none` leaves it unverified, so it names the authenticator's model only as the
    /// authenticator claims it.
    pub aaguid: [u8; 16],
    /// The transports the browser reported at registration.
    pub transports: Transports,
    /// What its person calls it.
    pub name: PasskeyName,
    /// When it was registered, in seconds since 1970.
    pub created_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transports_are_kept_up_to_sixteen_of_up_to_32_bytes_unknown_ones_too() {
        let unknown = vec!["usb".to_owned(), "a-transport-of-later-browsers".to_owned()];
        assert_eq!(
            Transports::try_from(unknown.clone()).unwrap().as_slice(),
            unknown.as_slice()
        );
        assert!(Transports::try_from(vec!["t".to_owned(); MAX_TRANSPORTS]).is_ok());
        assert_eq!(
            Transports::try_from(vec!["t".to_owned(); MAX_TRANSPORTS + 1]),
            Err(InvalidTransports)
        );
        assert!(Transports::try_from(vec!["t".repeat(MAX_TRANSPORT_BYTES)]).is_ok());
        assert_eq!(
            Transports::try_from(vec!["t".repeat(MAX_TRANSPORT_BYTES + 1)]),
            Err(InvalidTransports)
        );
    }

    #[test]
    fn a_passkey_name_may_be_empty_and_is_otherwise_a_trimmed_line() {
        assert_eq!("".parse::<PasskeyName>().unwrap().as_str(), "");
        assert_eq!("Laptop".parse::<PasskeyName>().unwrap().as_str(), "Laptop");
        assert_eq!(" Laptop".parse::<PasskeyName>(), Err(InvalidPasskeyName));
        assert_eq!("Lap\ntop".parse::<PasskeyName>(), Err(InvalidPasskeyName));
        assert!(
            "x".repeat(PASSKEY_NAME_MAX_CHARS)
                .parse::<PasskeyName>()
                .is_ok()
        );
        assert_eq!(
            "x".repeat(PASSKEY_NAME_MAX_CHARS + 1)
                .parse::<PasskeyName>(),
            Err(InvalidPasskeyName)
        );
    }
}
