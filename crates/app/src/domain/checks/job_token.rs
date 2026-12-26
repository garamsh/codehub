//! The job token: what a claim issues for the job's own environment to describe and report its job
//! with (ADR 0077). It is no principal and authorises nothing else.

use std::fmt;
use std::fmt::Write as _;

use sha2::{Digest, Sha256};

/// The random bytes a token is made of.
pub const JOB_TOKEN_BYTES: usize = 32;

/// A job token in clear, as its claim answers it. It is never stored.
#[derive(Clone, PartialEq, Eq)]
pub struct JobToken(String);

impl JobToken {
    /// The token made of `bytes`, which the caller draws at random.
    #[must_use]
    pub fn from_random(bytes: [u8; JOB_TOKEN_BYTES]) -> Self {
        let mut text = String::with_capacity(JOB_TOKEN_BYTES * 2);
        for byte in bytes {
            // Writing to a String cannot fail.
            let _ = write!(text, "{byte:02x}");
        }
        Self(text)
    }

    /// The token as a request presents it.
    #[must_use]
    pub fn presented(text: &str) -> Self {
        Self(text.to_owned())
    }

    /// The token's text.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// What a job record keeps of the token.
    #[must_use]
    pub fn hash(&self) -> JobTokenHash {
        JobTokenHash(Sha256::digest(self.0.as_bytes()).into())
    }
}

impl fmt::Debug for JobToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JobToken(redacted)")
    }
}

/// The SHA-256 of a job token.
#[derive(Clone, Copy, Debug)]
pub struct JobTokenHash([u8; 32]);

impl JobTokenHash {
    /// The hash a record stored as `bytes`.
    #[must_use]
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The hash's bytes.
    #[must_use]
    pub const fn bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Whether `other` is this hash, in time that does not depend on where they differ.
    #[must_use]
    pub fn matches(&self, other: &Self) -> bool {
        let difference = self
            .0
            .iter()
            .zip(other.0.iter())
            .fold(0_u8, |difference, (a, b)| difference | (a ^ b));
        std::hint::black_box(difference) == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_matches_its_own_hash_and_no_other() {
        let token = JobToken::from_random([7; JOB_TOKEN_BYTES]);
        let other = JobToken::from_random([8; JOB_TOKEN_BYTES]);

        assert!(
            token
                .hash()
                .matches(&JobToken::presented(token.expose()).hash())
        );
        assert!(!token.hash().matches(&other.hash()));
    }

    #[test]
    fn a_hash_matches_only_one_with_every_byte_the_same() {
        let hash = JobTokenHash::new([0; 32]);
        let mut first_and_last = [0; 32];
        first_and_last[0] = 1;
        first_and_last[31] = 1;

        assert!(hash.matches(&JobTokenHash::new([0; 32])));
        // Two bytes that differ alike cancel out under XOR; one different byte is the last compared.
        assert!(!hash.matches(&JobTokenHash::new(first_and_last)));
        let mut last = [0; 32];
        last[31] = 0xff;
        assert!(!hash.matches(&JobTokenHash::new(last)));
    }

    #[test]
    fn a_token_is_printed_redacted() {
        let token = JobToken::from_random([7; JOB_TOKEN_BYTES]);

        assert_eq!(format!("{token:?}"), "JobToken(redacted)");
    }
}
