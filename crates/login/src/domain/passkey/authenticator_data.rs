//! Authenticator data (WebAuthn Level 3, section 6.1): the RP ID's hash, the flags, the signature
//! counter and, where its flags say so, the attested credential data and the extensions.

use std::fmt;

use crate::domain::passkey::cbor::{self, CborError, Value};
use crate::domain::passkey::public_key::{CredentialPublicKey, PublicKeyError};

/// Flag UP: the user was present.
pub const USER_PRESENT: u8 = 0x01;
/// Flag UV: the user was verified.
pub const USER_VERIFIED: u8 = 0x04;
/// Flag BE: the credential may be backed up.
pub const BACKUP_ELIGIBLE: u8 = 0x08;
/// Flag BS: the credential is backed up.
pub const BACKED_UP: u8 = 0x10;
/// Flag AT: attested credential data follows.
pub const ATTESTED: u8 = 0x40;
/// Flag ED: extension data follows.
pub const EXTENSIONS: u8 = 0x80;

/// The longest credential id taken, in bytes (WebAuthn Level 3, section 4, "Credential ID").
pub const MAX_CREDENTIAL_ID: usize = 1023;

/// The bytes before the attested credential data: the RP ID's hash, the flags and the counter.
const FIXED: usize = 37;

/// Authenticator data, read.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AuthenticatorData {
    /// The SHA-256 of the RP ID the credential is scoped to.
    pub rp_id_hash: [u8; 32],
    /// The flags byte.
    pub flags: u8,
    /// The signature counter.
    pub sign_count: u32,
    /// The attested credential data, where flag AT is set.
    pub attested: Option<AttestedCredential>,
}

/// The attested credential data: the authenticator's AAGUID and the credential's id and public
/// key.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AttestedCredential {
    /// The AAGUID the authenticator reports, which attestation `none` leaves unverified.
    pub aaguid: [u8; 16],
    /// The credential id.
    pub id: Vec<u8>,
    /// The credential public key.
    pub public_key: CredentialPublicKey,
}

impl AuthenticatorData {
    /// Whether every flag of `flags` is set.
    #[must_use]
    pub fn has(&self, flags: u8) -> bool {
        self.flags & flags == flags
    }
}

/// Why authenticator data is refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AuthenticatorDataError {
    /// It ends before a part its flags announce.
    Truncated,
    /// A credential id is empty or longer than [`MAX_CREDENTIAL_ID`].
    CredentialIdLength,
    /// The credential public key is refused.
    PublicKey(PublicKeyError),
    /// The extensions are not one CBOR map.
    Extensions(CborError),
    /// Bytes follow the last part its flags announce.
    TrailingBytes,
}

impl fmt::Display for AuthenticatorDataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("the authenticator data ends early"),
            Self::CredentialIdLength => f.write_str("the credential id is empty or too long"),
            Self::PublicKey(error) => write!(f, "{error}"),
            Self::Extensions(error) => write!(f, "the authenticator extensions: {error}"),
            Self::TrailingBytes => f.write_str("bytes follow the authenticator data"),
        }
    }
}

impl std::error::Error for AuthenticatorDataError {}

impl TryFrom<&[u8]> for AuthenticatorData {
    type Error = AuthenticatorDataError;

    fn try_from(data: &[u8]) -> Result<Self, Self::Error> {
        let (fixed, mut rest) = data
            .split_at_checked(FIXED)
            .ok_or(AuthenticatorDataError::Truncated)?;
        let mut rp_id_hash = [0_u8; 32];
        let (hash, tail) = fixed.split_at(32);
        rp_id_hash.copy_from_slice(hash);
        let &[flags, a, b, c, d] = tail else {
            return Err(AuthenticatorDataError::Truncated);
        };
        let attested = if flags & ATTESTED == ATTESTED {
            let (credential, after) = attested_credential(rest)?;
            rest = after;
            Some(credential)
        } else {
            None
        };
        if flags & EXTENSIONS == EXTENSIONS {
            let (extensions, after) =
                cbor::read_prefix(rest).map_err(AuthenticatorDataError::Extensions)?;
            if !matches!(extensions, Value::Map(_)) {
                return Err(AuthenticatorDataError::Extensions(CborError::Unsupported));
            }
            rest = after;
        }
        if !rest.is_empty() {
            return Err(AuthenticatorDataError::TrailingBytes);
        }
        Ok(Self {
            rp_id_hash,
            flags,
            sign_count: u32::from_be_bytes([a, b, c, d]),
            attested,
        })
    }
}

/// The attested credential data `data` starts with (WebAuthn Level 3, section 6.5.2), and the
/// bytes after it.
fn attested_credential(data: &[u8]) -> Result<(AttestedCredential, &[u8]), AuthenticatorDataError> {
    let (aaguid, rest) = data
        .split_at_checked(16)
        .ok_or(AuthenticatorDataError::Truncated)?;
    let mut aaguid_bytes = [0_u8; 16];
    aaguid_bytes.copy_from_slice(aaguid);
    let (length, rest) = rest
        .split_at_checked(2)
        .ok_or(AuthenticatorDataError::Truncated)?;
    let &[high, low] = length else {
        return Err(AuthenticatorDataError::Truncated);
    };
    let length = usize::from(u16::from_be_bytes([high, low]));
    if length == 0 || length > MAX_CREDENTIAL_ID {
        return Err(AuthenticatorDataError::CredentialIdLength);
    }
    let (id, rest) = rest
        .split_at_checked(length)
        .ok_or(AuthenticatorDataError::Truncated)?;
    let (key, after) = cbor::read_prefix(rest)
        .map_err(|error| AuthenticatorDataError::PublicKey(PublicKeyError::Cbor(error)))?;
    let encoded = rest
        .get(..rest.len() - after.len())
        .ok_or(AuthenticatorDataError::Truncated)?;
    let public_key = CredentialPublicKey::from_value(&key, encoded)
        .map_err(AuthenticatorDataError::PublicKey)?;
    Ok((
        AttestedCredential {
            aaguid: aaguid_bytes,
            id: id.to_vec(),
            public_key,
        },
        after,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Authenticator data of an assertion: an RP ID hash of sevens, `flags` and counter 5.
    fn assertion(flags: u8) -> Vec<u8> {
        let mut data = vec![7; 32];
        data.push(flags);
        data.extend(5_u32.to_be_bytes());
        data
    }

    #[test]
    fn reads_an_assertions_data_and_refuses_it_short_or_with_bytes_after_it() {
        let data = assertion(USER_PRESENT | USER_VERIFIED);
        let read = AuthenticatorData::try_from(data.as_slice()).unwrap();
        assert_eq!(read.rp_id_hash, [7; 32]);
        assert!(read.has(USER_PRESENT | USER_VERIFIED));
        assert!(!read.has(BACKUP_ELIGIBLE));
        assert_eq!(read.sign_count, 5);
        assert_eq!(read.attested, None);

        assert_eq!(
            AuthenticatorData::try_from(&data[..36]),
            Err(AuthenticatorDataError::Truncated)
        );
        let mut longer = data.clone();
        longer.push(0);
        assert_eq!(
            AuthenticatorData::try_from(longer.as_slice()),
            Err(AuthenticatorDataError::TrailingBytes)
        );
    }

    #[test]
    fn reads_extensions_only_as_one_map_after_the_flag_that_announces_them() {
        let mut data = assertion(USER_PRESENT | EXTENSIONS);
        // {"credProtect": 2}
        data.extend([0xa1, 0x6b]);
        data.extend(b"credProtect");
        data.push(0x02);
        assert!(AuthenticatorData::try_from(data.as_slice()).is_ok());

        let mut unannounced = data.clone();
        unannounced[32] = USER_PRESENT;
        assert_eq!(
            AuthenticatorData::try_from(unannounced.as_slice()),
            Err(AuthenticatorDataError::TrailingBytes)
        );
        let mut not_a_map = assertion(USER_PRESENT | EXTENSIONS);
        not_a_map.push(0x02);
        assert_eq!(
            AuthenticatorData::try_from(not_a_map.as_slice()),
            Err(AuthenticatorDataError::Extensions(CborError::Unsupported))
        );
        let mut indefinite = assertion(USER_PRESENT | EXTENSIONS);
        indefinite.extend([0xbf, 0xff]);
        assert_eq!(
            AuthenticatorData::try_from(indefinite.as_slice()),
            Err(AuthenticatorDataError::Extensions(
                CborError::IndefiniteLength
            ))
        );
    }

    #[test]
    fn refuses_attested_credential_data_with_an_empty_or_overlong_id() {
        let with_id = |length: u16| {
            let mut data = assertion(USER_PRESENT | ATTESTED);
            data.extend([0; 16]);
            data.extend(length.to_be_bytes());
            data.extend(vec![1; usize::from(length)]);
            data.extend([0xa0]);
            data
        };
        // A key that is an empty map is refused, after the id is read.
        assert_eq!(
            AuthenticatorData::try_from(with_id(16).as_slice()),
            Err(AuthenticatorDataError::PublicKey(PublicKeyError::Form))
        );
        assert_eq!(
            AuthenticatorData::try_from(with_id(1023).as_slice()),
            Err(AuthenticatorDataError::PublicKey(PublicKeyError::Form))
        );
        assert_eq!(
            AuthenticatorData::try_from(with_id(0).as_slice()),
            Err(AuthenticatorDataError::CredentialIdLength)
        );
        assert_eq!(
            AuthenticatorData::try_from(with_id(1024).as_slice()),
            Err(AuthenticatorDataError::CredentialIdLength)
        );
    }
}
