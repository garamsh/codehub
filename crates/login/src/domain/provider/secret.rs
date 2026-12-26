//! The credentials the provider hands out once and keeps only as hashes: authorization codes,
//! device codes and refresh tokens, and the access tokens it signs.

use std::fmt;

use aws_lc_rs::digest::{SHA256, digest};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// How many random bytes a credential is drawn from: 256 bits.
pub const SECRET_BYTES: usize = 32;

/// What a credential's `Debug` prints in its place, so that a credential logged by accident is not
/// handed out.
pub const REDACTED: &str = "<redacted>";

/// How many random bytes a token id, `jti`, is drawn from: 128 bits.
pub const TOKEN_ID_BYTES: usize = 16;

/// A credential the provider draws at random and hands out once. Its `Debug` prints
/// [`REDACTED`].
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Secret").field(&REDACTED).finish()
    }
}

impl Secret {
    /// The credential of `random`, which the caller draws at random, in base64url without
    /// padding.
    #[must_use]
    pub fn from_random(random: [u8; SECRET_BYTES]) -> Self {
        Self(URL_SAFE_NO_PAD.encode(random))
    }

    /// The credential as it is handed out.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The hash the store keeps of it.
    #[must_use]
    pub fn hash(&self) -> SecretHash {
        SecretHash::of(&self.0)
    }
}

/// The SHA-256 of a credential as it is presented: what the store keeps, so that reading the
/// store hands out no credential.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct SecretHash([u8; 32]);

impl SecretHash {
    /// The hash of `presented`, a credential as a request carries it.
    #[must_use]
    pub fn of(presented: &str) -> Self {
        let mut bytes = [0_u8; 32];
        bytes.copy_from_slice(digest(&SHA256, presented.as_bytes()).as_ref());
        Self(bytes)
    }

    /// A hash the store kept, read back.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The hash as the store keeps it.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// The id of a token, `jti` (RFC 7519, section 4.1.7), of `random`, which the caller draws at
/// random, in base64url without padding.
#[must_use]
pub fn token_id(random: [u8; TOKEN_ID_BYTES]) -> String {
    URL_SAFE_NO_PAD.encode(random)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_is_its_random_bytes_in_base64url_and_hashes_as_presented() {
        let secret = Secret::from_random([0xfb; SECRET_BYTES]);

        assert_eq!(secret.as_str().len(), 43);
        assert!(!secret.as_str().contains(['+', '/', '=']));
        assert_eq!(secret.hash(), SecretHash::of(secret.as_str()));
        assert_ne!(secret.hash(), SecretHash::of("another"));
    }

    #[test]
    fn a_secret_debugs_as_redacted() {
        let secret = Secret::from_random([0xfb; SECRET_BYTES]);

        let printed = format!("{secret:?}");
        assert_eq!(printed, "Secret(\"<redacted>\")");
        assert!(!printed.contains(secret.as_str()));
    }
}
