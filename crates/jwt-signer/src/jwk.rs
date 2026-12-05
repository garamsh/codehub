//! Public keys as JWKs (RFC 7517), named by their RFC 7638 thumbprint, and the check of a
//! signature against one.

use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::rsa;
use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_FIXED, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey, VerificationAlgorithm,
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

use crate::{Algorithm, SigningError};

/// The DER prefix of a P-256 `SubjectPublicKeyInfo`, before its 65-byte uncompressed point
/// (RFC 5480): the `id-ecPublicKey` and `prime256v1` identifiers and the bit string's header.
const P256_SPKI_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

/// The length of an uncompressed P-256 point: the `0x04` tag and two 32-byte coordinates.
const P256_POINT: usize = 65;

/// A public key a token is verified with.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Jwk {
    /// The key's name, which a token's header carries.
    pub kid: String,
    /// The algorithm the key verifies.
    pub alg: String,
    /// Always `sig`: the key verifies signatures.
    #[serde(rename = "use")]
    pub usage: String,
    /// The key itself.
    #[serde(flatten)]
    pub key: PublicKey,
}

/// The members of a JWK that carry the key, by its type.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(tag = "kty")]
pub enum PublicKey {
    /// An RSA key: its modulus and exponent, base64url and unsigned big-endian.
    #[serde(rename = "RSA")]
    Rsa { n: String, e: String },
    /// An elliptic-curve key: its curve and the coordinates of its point, base64url.
    #[serde(rename = "EC")]
    Ec { crv: String, x: String, y: String },
}

/// A set of public keys, as a JWKS route serves it.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct JwkSet {
    /// The keys, the newest first.
    pub keys: Vec<Jwk>,
}

/// A public key as a signer holds it: its JWK and the bytes a signature is checked against.
#[derive(Clone, Debug)]
pub(crate) struct Key {
    pub(crate) algorithm: Algorithm,
    pub(crate) jwk: Jwk,
    verifying: Vec<u8>,
}

impl Key {
    /// The key of a DER `SubjectPublicKeyInfo`, RSA or P-256, named by `kid` or else by its
    /// thumbprint.
    pub(crate) fn from_spki(der: &[u8], kid: Option<&str>) -> Result<Self, SigningError> {
        match der.strip_prefix(&P256_SPKI_PREFIX) {
            Some(point) => Self::p256(point, kid),
            None => {
                let key = rsa::PublicKey::from_der(der)
                    .map_err(|_| SigningError::new("the public key is neither RSA nor P-256"))?;
                Ok(Self::rsa(&key, kid))
            }
        }
    }

    /// The key of an RSA public key.
    pub(crate) fn rsa(key: &rsa::PublicKey, kid: Option<&str>) -> Self {
        let n = URL_SAFE_NO_PAD.encode(key.modulus().big_endian_without_leading_zero());
        let e = URL_SAFE_NO_PAD.encode(key.exponent().big_endian_without_leading_zero());
        let thumbprint = thumbprint(&format!(r#"{{"e":"{e}","kty":"RSA","n":"{n}"}}"#));
        Self::new(
            Algorithm::Rs256,
            kid,
            thumbprint,
            PublicKey::Rsa { n, e },
            key.as_ref().to_vec(),
        )
    }

    /// The key of an uncompressed P-256 point.
    pub(crate) fn p256(point: &[u8], kid: Option<&str>) -> Result<Self, SigningError> {
        let coordinates = match point.split_first() {
            Some((0x04, coordinates)) if point.len() == P256_POINT => coordinates,
            _ => return Err(SigningError::new("the P-256 point is not uncompressed")),
        };
        let (x, y) = coordinates.split_at(coordinates.len() / 2);
        let x = URL_SAFE_NO_PAD.encode(x);
        let y = URL_SAFE_NO_PAD.encode(y);
        let thumbprint = thumbprint(&format!(
            r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#
        ));
        Ok(Self::new(
            Algorithm::Es256,
            kid,
            thumbprint,
            PublicKey::Ec {
                crv: "P-256".to_owned(),
                x,
                y,
            },
            point.to_vec(),
        ))
    }

    fn new(
        algorithm: Algorithm,
        kid: Option<&str>,
        thumbprint: String,
        key: PublicKey,
        verifying: Vec<u8>,
    ) -> Self {
        Self {
            algorithm,
            jwk: Jwk {
                kid: kid.map_or(thumbprint, str::to_owned),
                alg: algorithm.name().to_owned(),
                usage: "sig".to_owned(),
                key,
            },
            verifying,
        }
    }

    /// The key's name.
    pub(crate) fn kid(&self) -> &str {
        &self.jwk.kid
    }

    /// Whether `signature` is this key's JWS signature of `message`.
    pub(crate) fn verify(&self, message: &[u8], signature: &[u8]) -> Result<(), SigningError> {
        let algorithm: &'static dyn VerificationAlgorithm = match self.algorithm {
            Algorithm::Rs256 => &RSA_PKCS1_2048_8192_SHA256,
            Algorithm::Es256 => &ECDSA_P256_SHA256_FIXED,
        };
        UnparsedPublicKey::new(algorithm, &self.verifying)
            .verify(message, signature)
            .map_err(|_| {
                SigningError::new(format!(
                    "the signature does not verify with the {} key {}",
                    self.algorithm.name(),
                    self.jwk.kid
                ))
            })
    }
}

/// The RFC 7638 thumbprint of a JWK's required members in their canonical form.
fn thumbprint(canonical: &str) -> String {
    URL_SAFE_NO_PAD.encode(digest(&SHA256, canonical.as_bytes()))
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::encoding::AsDer as _;
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::rsa::KeySize;
    use aws_lc_rs::signature::{
        ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _, RSA_PKCS1_SHA256, RsaKeyPair,
    };
    use jsonwebtoken::jwk::ThumbprintHash;

    use super::*;

    /// The thumbprint jsonwebtoken computes for `key`, an implementation independent of this one.
    fn oracle(key: &Key) -> String {
        let jwk: jsonwebtoken::jwk::Jwk =
            serde_json::from_value(serde_json::to_value(&key.jwk).unwrap()).unwrap();
        jwk.thumbprint(ThumbprintHash::SHA256).unwrap()
    }

    #[test]
    fn an_rsa_key_is_named_by_its_thumbprint_and_verifies_its_signature() {
        let pair = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
        let spki = pair.public_key().as_der().unwrap();
        let key = Key::from_spki(spki.as_ref(), None).unwrap();
        let mut signature = vec![0; pair.public_modulus_len()];
        pair.sign(
            &RSA_PKCS1_SHA256,
            &SystemRandom::new(),
            b"m",
            &mut signature,
        )
        .unwrap();

        assert_eq!(key.algorithm, Algorithm::Rs256);
        assert_eq!(key.kid(), oracle(&key));
        assert_eq!(key.verify(b"m", &signature), Ok(()));
        assert!(key.verify(b"other", &signature).is_err());
    }

    #[test]
    fn a_p256_key_is_named_by_its_thumbprint_and_verifies_its_signature() {
        let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
        let spki = pair.public_key().as_der().unwrap();
        let key = Key::from_spki(spki.as_ref(), None).unwrap();
        let signature = pair.sign(&SystemRandom::new(), b"m").unwrap();

        assert_eq!(key.algorithm, Algorithm::Es256);
        assert_eq!(key.kid(), oracle(&key));
        assert_eq!(key.verify(b"m", signature.as_ref()), Ok(()));
        assert!(key.verify(b"other", signature.as_ref()).is_err());
    }

    #[test]
    fn a_named_key_keeps_its_name() {
        let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
        let spki = pair.public_key().as_der().unwrap();

        assert_eq!(
            Key::from_spki(spki.as_ref(), Some("k1")).unwrap().kid(),
            "k1"
        );
    }

    #[test]
    fn a_key_of_another_curve_is_refused() {
        let p384 =
            EcdsaKeyPair::generate(&aws_lc_rs::signature::ECDSA_P384_SHA384_FIXED_SIGNING).unwrap();
        let p256 = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();

        // The control: the same encoding of a P-256 key is read.
        assert!(Key::from_spki(p256.public_key().as_der().unwrap().as_ref(), None).is_ok());
        assert!(Key::from_spki(p384.public_key().as_der().unwrap().as_ref(), None).is_err());
    }
}
