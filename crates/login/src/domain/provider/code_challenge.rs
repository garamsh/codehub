//! Proof Key for Code Exchange (RFC 7636): the challenge an authorization request carries and the
//! check of the verifier its token request presents. Only the `S256` method is taken (ADR 0108).

use std::fmt;

use aws_lc_rs::constant_time::verify_slices_are_equal;
use aws_lc_rs::digest::{SHA256, digest};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// The one code challenge method taken (RFC 7636, section 4.2).
pub const S256: &str = "S256";

/// The length of an `S256` challenge: a SHA-256 in base64url without padding.
const CHALLENGE_LENGTH: usize = 43;

/// The shortest and longest code verifier (RFC 7636, section 4.1).
const VERIFIER_LENGTHS: std::ops::RangeInclusive<usize> = 43..=128;

/// An `S256` code challenge: the base64url SHA-256 of the verifier the client keeps.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CodeChallenge(String);

/// Why an authorization request's code challenge is refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InvalidCodeChallenge {
    /// The request carries no code challenge: PKCE is required (ADR 0108).
    Missing,
    /// The method is not `S256`, `plain` and an absent method (which means `plain`, RFC 7636
    /// section 4.3) included.
    Method,
    /// The challenge is not 43 base64url characters.
    Form,
}

impl InvalidCodeChallenge {
    /// What is wrong, as an `error_description` says it.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Missing => "code_challenge is required",
            Self::Method => "code_challenge_method must be S256",
            Self::Form => "code_challenge is a base64url SHA-256",
        }
    }
}

impl fmt::Display for InvalidCodeChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.description())
    }
}

impl std::error::Error for InvalidCodeChallenge {}

/// Whether `byte` is a character of base64url without padding.
fn is_base64url(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
}

/// Whether `byte` is an unreserved character, which a code verifier is made of (RFC 7636,
/// section 4.1).
fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

impl CodeChallenge {
    /// The challenge of an authorization request's `code_challenge` and `code_challenge_method`.
    ///
    /// # Errors
    ///
    /// [`InvalidCodeChallenge`] where the challenge is missing, the method is not `S256`, or the
    /// challenge is not the base64url form of a SHA-256.
    pub fn from_request(
        challenge: Option<&str>,
        method: Option<&str>,
    ) -> Result<Self, InvalidCodeChallenge> {
        let challenge = challenge.ok_or(InvalidCodeChallenge::Missing)?;
        if method != Some(S256) {
            return Err(InvalidCodeChallenge::Method);
        }
        Self::from_stored(challenge)
    }

    /// A challenge kept by the store, read back.
    ///
    /// # Errors
    ///
    /// [`InvalidCodeChallenge::Form`] where `challenge` is not 43 base64url characters.
    pub fn from_stored(challenge: &str) -> Result<Self, InvalidCodeChallenge> {
        if challenge.len() != CHALLENGE_LENGTH || !challenge.bytes().all(is_base64url) {
            return Err(InvalidCodeChallenge::Form);
        }
        Ok(Self(challenge.to_owned()))
    }

    /// The challenge as the store keeps it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `verifier`, a code verifier of 43 to 128 unreserved characters, hashes to this
    /// challenge. The comparison takes the same time wherever the two differ.
    #[must_use]
    pub fn is_met_by(&self, verifier: &str) -> bool {
        if !VERIFIER_LENGTHS.contains(&verifier.len()) || !verifier.bytes().all(is_unreserved) {
            return false;
        }
        let hashed = URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes()));
        verify_slices_are_equal(hashed.as_bytes(), self.0.as_bytes()).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The verifier and challenge of RFC 7636, appendix B.
    const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

    #[test]
    fn the_verifier_of_rfc_7636_meets_its_challenge_and_another_does_not() {
        let challenge = CodeChallenge::from_request(Some(CHALLENGE), Some(S256)).unwrap();

        assert!(challenge.is_met_by(VERIFIER));
        assert!(!challenge.is_met_by("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXl"));
    }

    #[test]
    fn a_verifier_outside_the_lengths_or_characters_of_rfc_7636_meets_nothing() {
        // The challenge of a 42-character verifier: right hash, wrong length.
        let short = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjX";
        let hashed = URL_SAFE_NO_PAD.encode(digest(&SHA256, short.as_bytes()));
        let challenge = CodeChallenge::from_stored(&hashed).unwrap();
        assert!(!challenge.is_met_by(short));

        let with_space = "dBjftJeZ4CVP mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let hashed = URL_SAFE_NO_PAD.encode(digest(&SHA256, with_space.as_bytes()));
        let challenge = CodeChallenge::from_stored(&hashed).unwrap();
        assert!(!challenge.is_met_by(with_space));
    }

    #[test]
    fn refuses_a_request_without_a_challenge_or_with_plain() {
        assert!(CodeChallenge::from_request(Some(CHALLENGE), Some("S256")).is_ok());

        assert_eq!(
            CodeChallenge::from_request(None, Some("S256")),
            Err(InvalidCodeChallenge::Missing)
        );
        assert_eq!(
            CodeChallenge::from_request(Some(CHALLENGE), Some("plain")),
            Err(InvalidCodeChallenge::Method)
        );
        assert_eq!(
            CodeChallenge::from_request(Some(CHALLENGE), None),
            Err(InvalidCodeChallenge::Method)
        );
        assert_eq!(
            CodeChallenge::from_request(Some("short"), Some("S256")),
            Err(InvalidCodeChallenge::Form)
        );
    }
}
