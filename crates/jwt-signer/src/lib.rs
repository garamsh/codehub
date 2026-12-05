//! Signs JWTs with a key held in a PEM file or in OpenBao Transit, and publishes the public keys
//! tokens are verified with as a JWK Set (RFC 7517), each named by its RFC 7638 thumbprint
//! (ADR 0068).
//!
//! A signer is chosen by configuration and held as `Arc<dyn Signer>`; its callers never see the
//! key. The algorithm follows the key: RS256 for RSA and ES256 for P-256.

use std::fmt;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

mod file;
mod jwk;
mod transit;

pub use file::FileSigner;
pub use jwk::{Jwk, JwkSet};
pub use transit::{Transit, TransitSettings, TransitSigner};

/// How long a published key set may be cached: the `max-age` it is served with. A new Transit
/// version signs only once it is older than this and the signer's own refresh together, so that
/// a verifier honouring it has read the version before it meets a token signed with it.
pub const MAX_AGE: Duration = Duration::from_secs(300);

/// A JWS algorithm codehub signs with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Algorithm {
    /// RSASSA-PKCS1-v1_5 with SHA-256.
    Rs256,
    /// ECDSA on P-256 with SHA-256.
    Es256,
}

impl Algorithm {
    /// The algorithm's JWA name, as it goes in `alg`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Rs256 => "RS256",
            Self::Es256 => "ES256",
        }
    }
}

/// Why nothing was signed or no key published; carries a description that names no secret.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SigningError(String);

impl SigningError {
    /// The refusal `description` explains; it must name no secret, since it is logged.
    pub fn new(description: impl fmt::Display) -> Self {
        Self(description.to_string())
    }
}

impl fmt::Display for SigningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SigningError {}

/// Signs JWTs and publishes the keys they are verified with.
#[async_trait::async_trait]
pub trait Signer: Send + Sync {
    /// `claims` as a compact JWS whose header names the algorithm, `typ` and the `kid` of the key
    /// that signed it.
    ///
    /// # Errors
    ///
    /// [`SigningError`] where the key cannot be reached or its signature does not verify.
    async fn sign(&self, typ: &str, claims: &serde_json::Value) -> Result<String, SigningError>;

    /// The public keys a token this signer signs is verified with: at most two, the newest first.
    ///
    /// # Errors
    ///
    /// [`SigningError`] where no key has been read yet and none can be read now.
    async fn public_keys(&self) -> Result<JwkSet, SigningError>;
}

/// The JWS signing input of `claims` under a header of `algorithm`, `typ` and `kid`: the base64url
/// header and payload joined by a dot (RFC 7515 §5.1).
pub(crate) fn signing_input(
    algorithm: Algorithm,
    kid: &str,
    typ: &str,
    claims: &serde_json::Value,
) -> Result<String, SigningError> {
    let header = serde_json::json!({ "alg": algorithm.name(), "typ": typ, "kid": kid });
    let header = serde_json::to_vec(&header).map_err(SigningError::new)?;
    let payload = serde_json::to_vec(claims).map_err(SigningError::new)?;
    Ok(format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header),
        URL_SAFE_NO_PAD.encode(payload)
    ))
}

/// The compact JWS of `input` and its `signature`.
pub(crate) fn compact(input: &str, signature: &[u8]) -> String {
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_signing_input_carries_the_header_and_the_claims() {
        let input = signing_input(
            Algorithm::Rs256,
            "k1",
            "client-authentication+jwt",
            &serde_json::json!({ "sub": "s" }),
        )
        .unwrap();
        let (header, payload) = input.split_once('.').unwrap();
        let header: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).unwrap()).unwrap();
        let payload: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap();

        assert_eq!(
            header,
            serde_json::json!({ "alg": "RS256", "typ": "client-authentication+jwt", "kid": "k1" })
        );
        assert_eq!(payload, serde_json::json!({ "sub": "s" }));
    }
}
