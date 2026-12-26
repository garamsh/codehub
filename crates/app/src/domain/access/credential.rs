//! The credential a caller presents with a request.

use std::fmt;
use std::str::FromStr;

/// Why text is not a credential: it is empty.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct EmptyCredential;

impl fmt::Display for EmptyCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a credential is not empty")
    }
}

impl std::error::Error for EmptyCredential {}

/// An opaque bearer string, as presented. Its [`Debug`] form hides it.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Credential(String);

impl Credential {
    /// The credential as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Credential {
    type Err = EmptyCredential;

    fn from_str(text: &str) -> Result<Self, EmptyCredential> {
        if text.is_empty() {
            Err(EmptyCredential)
        } else {
            Ok(Self(text.to_owned()))
        }
    }
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credential(..)")
    }
}

/// How a request presents its credential in its `Authorization` header.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scheme {
    /// `Bearer` (RFC 6750): whoever holds the token may use it.
    Bearer,
    /// `DPoP` (RFC 9449 §7.1): the token goes with a proof of the key it is bound to.
    Dpop,
}

/// A DPoP proof the request's boundary has checked (RFC 9449 §4.3): signed by the key it names, for
/// the request's method and URL, and over the hash of the token it goes with. What the boundary
/// cannot judge, whether the token is bound to that key, whether the proof is fresh and whether it
/// was seen before, is the application's (ADR 0102).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct KeyProof {
    thumbprint: String,
    id: String,
    issued_at: u64,
}

impl KeyProof {
    /// A proof by the key whose RFC 7638 SHA-256 thumbprint is `thumbprint`, with the `jti` `id`,
    /// issued at `issued_at` in seconds since the Unix epoch.
    #[must_use]
    pub const fn new(thumbprint: String, id: String, issued_at: u64) -> Self {
        Self {
            thumbprint,
            id,
            issued_at,
        }
    }

    /// The thumbprint of the key that signed the proof, as a token's `cnf.jkt` names a key.
    #[must_use]
    pub fn thumbprint(&self) -> &str {
        &self.thumbprint
    }

    /// The proof's `jti`.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The proof's `iat`, in seconds since the Unix epoch.
    #[must_use]
    pub const fn issued_at(&self) -> u64 {
        self.issued_at
    }
}

/// A credential as a request presents it: the token, the scheme it is sent under, and the DPoP
/// proof that goes with it where the request carries one.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Presentation {
    credential: Credential,
    scheme: Scheme,
    proof: Option<KeyProof>,
}

impl Presentation {
    /// `credential` sent as a bearer token, with no proof.
    #[must_use]
    pub const fn bearer(credential: Credential) -> Self {
        Self {
            credential,
            scheme: Scheme::Bearer,
            proof: None,
        }
    }

    /// `credential` sent under the `DPoP` scheme with `proof`.
    #[must_use]
    pub const fn dpop(credential: Credential, proof: KeyProof) -> Self {
        Self {
            credential,
            scheme: Scheme::Dpop,
            proof: Some(proof),
        }
    }

    /// The token.
    #[must_use]
    pub const fn credential(&self) -> &Credential {
        &self.credential
    }

    /// The scheme the token is sent under.
    #[must_use]
    pub const fn scheme(&self) -> Scheme {
        self.scheme
    }

    /// The DPoP proof that goes with the token, where the request carries one.
    #[must_use]
    pub const fn proof(&self) -> Option<&KeyProof> {
        self.proof.as_ref()
    }
}

/// Text presented as a bearer token.
impl FromStr for Presentation {
    type Err = EmptyCredential;

    fn from_str(text: &str) -> Result<Self, EmptyCredential> {
        text.parse().map(Self::bearer)
    }
}
