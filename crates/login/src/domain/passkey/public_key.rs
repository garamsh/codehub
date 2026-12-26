//! A credential's public key as a COSE_Key (RFC 9052, section 7; RFC 9053), of the three
//! algorithms the login module takes (issue #470, lead decision of 2026-12-26), and the check of
//! a signature by it.

use std::fmt;

use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_ASN1, ED25519, ParsedPublicKey, RSA_PKCS1_2048_8192_SHA256,
    RsaPublicKeyComponents,
};

use crate::domain::passkey::cbor::{self, CborError, Value};

/// ES256, ECDSA with SHA-256 on P-256 (RFC 9053, section 2.1).
pub const ES256: i64 = -7;

/// EdDSA, here Ed25519 (RFC 9053, section 2.2).
pub const EDDSA: i64 = -8;

/// RS256, RSASSA-PKCS1-v1_5 with SHA-256 (RFC 8812, section 2).
pub const RS256: i64 = -257;

/// The algorithms a passkey may use, in the order the login module prefers them.
pub const ALGORITHMS: [i64; 3] = [ES256, EDDSA, RS256];

/// The shortest RSA modulus taken, in bytes: 2048 bits.
const RSA_MIN_MODULUS: usize = 256;

/// The longest RSA modulus taken, in bytes: 8192 bits.
const RSA_MAX_MODULUS: usize = 1024;

/// The longest RSA public exponent taken, in bytes.
const RSA_MAX_EXPONENT: usize = 4;

/// A credential's public key, read from its COSE_Key and checked to be a key of its algorithm.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CredentialPublicKey {
    /// The COSE_Key as the authenticator encoded it, which is what the store keeps.
    encoded: Vec<u8>,
    key: Key,
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum Key {
    /// The uncompressed P-256 point, `0x04 || x || y`.
    Es256(Vec<u8>),
    /// The 32 bytes of an Ed25519 public key.
    Ed25519(Vec<u8>),
    /// An RSA modulus and public exponent, big-endian without leading zeros.
    Rs256 { n: Vec<u8>, e: Vec<u8> },
}

/// Why a COSE_Key is refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PublicKeyError {
    /// It is not CBOR of the shapes read here.
    Cbor(CborError),
    /// It is not a map, or misses or mistypes a parameter its key type needs.
    Form,
    /// Its algorithm, key type or curve is not one of ES256 on P-256, EdDSA on Ed25519 and RS256.
    UnsupportedAlgorithm,
    /// Its parameters are not a public key of its algorithm.
    InvalidKey,
}

impl fmt::Display for PublicKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cbor(error) => write!(f, "the credential public key: {error}"),
            Self::Form => f.write_str("the credential public key is not a COSE_Key of its type"),
            Self::UnsupportedAlgorithm => f.write_str(
                "the credential public key is not ES256 on P-256, EdDSA on Ed25519 or RS256",
            ),
            Self::InvalidKey => {
                f.write_str("the credential public key is not a public key of its algorithm")
            }
        }
    }
}

impl std::error::Error for PublicKeyError {}

/// The integer of `value`, if it is one.
fn integer(value: Option<&Value<'_>>) -> Option<i128> {
    match value {
        Some(Value::Integer(integer)) => Some(*integer),
        Some(_) | None => None,
    }
}

/// The bytes of `value`, if it is a byte string.
fn bytes<'a>(value: Option<&Value<'a>>) -> Result<&'a [u8], PublicKeyError> {
    match value {
        Some(Value::Bytes(bytes)) => Ok(bytes),
        Some(_) | None => Err(PublicKeyError::Form),
    }
}

/// The value of COSE_Key parameter `label` in `map`.
fn parameter<'m, 'a>(map: &'m Value<'a>, label: i128) -> Option<&'m Value<'a>> {
    map.get(&Value::Integer(label))
}

impl CredentialPublicKey {
    /// The key of the COSE_Key `map`, a value read from `encoded`.
    fn of_map(map: &Value<'_>, encoded: Vec<u8>) -> Result<Self, PublicKeyError> {
        if !matches!(map, Value::Map(_)) {
            return Err(PublicKeyError::Form);
        }
        let key_type = integer(parameter(map, 1)).ok_or(PublicKeyError::Form)?;
        let algorithm = integer(parameter(map, 3)).ok_or(PublicKeyError::Form)?;
        let key = match (key_type, algorithm) {
            // EC2 (RFC 9053, section 7.1.1): crv -1, x -2, y -3.
            (2, -7) => {
                if integer(parameter(map, -1)) != Some(1) {
                    return Err(PublicKeyError::UnsupportedAlgorithm);
                }
                let (x, y) = (bytes(parameter(map, -2))?, bytes(parameter(map, -3))?);
                if x.len() != 32 || y.len() != 32 {
                    return Err(PublicKeyError::InvalidKey);
                }
                let point = [&[0x04], x, y].concat();
                ParsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &point)
                    .map_err(|_| PublicKeyError::InvalidKey)?;
                Key::Es256(point)
            }
            // OKP (RFC 9053, section 7.2): crv -1, x -2.
            (1, -8) => {
                if integer(parameter(map, -1)) != Some(6) {
                    return Err(PublicKeyError::UnsupportedAlgorithm);
                }
                let x = bytes(parameter(map, -2))?;
                // The parser also takes a key wrapped in DER, which a COSE_Key's `x` never is.
                if x.len() != 32 {
                    return Err(PublicKeyError::InvalidKey);
                }
                ParsedPublicKey::new(&ED25519, x).map_err(|_| PublicKeyError::InvalidKey)?;
                Key::Ed25519(x.to_vec())
            }
            // RSA (RFC 8230, section 4): n -1, e -2.
            (3, -257) => {
                let (n, e) = (bytes(parameter(map, -1))?, bytes(parameter(map, -2))?);
                let fits = (RSA_MIN_MODULUS..=RSA_MAX_MODULUS).contains(&n.len())
                    && n.first().is_some_and(|byte| *byte != 0)
                    && (1..=RSA_MAX_EXPONENT).contains(&e.len())
                    && e.first().is_some_and(|byte| *byte != 0)
                    && e.last().is_some_and(|byte| byte & 1 == 1)
                    && e != [1];
                if !fits {
                    return Err(PublicKeyError::InvalidKey);
                }
                Key::Rs256 {
                    n: n.to_vec(),
                    e: e.to_vec(),
                }
            }
            _ => return Err(PublicKeyError::UnsupportedAlgorithm),
        };
        Ok(Self { encoded, key })
    }

    /// The key the COSE_Key value `map` holds, where `encoded` is the CBOR it was read from.
    ///
    /// # Errors
    ///
    /// A [`PublicKeyError`] where it is not a key of ES256, EdDSA or RS256.
    pub fn from_value(map: &Value<'_>, encoded: &[u8]) -> Result<Self, PublicKeyError> {
        Self::of_map(map, encoded.to_vec())
    }

    /// The key a store kept as its COSE_Key `encoded`.
    ///
    /// # Errors
    ///
    /// A [`PublicKeyError`] where `encoded` is not one COSE_Key of ES256, EdDSA or RS256.
    pub fn from_encoded(encoded: &[u8]) -> Result<Self, PublicKeyError> {
        let map = cbor::read(encoded).map_err(PublicKeyError::Cbor)?;
        Self::of_map(&map, encoded.to_vec())
    }

    /// The COSE_Key as the authenticator encoded it.
    #[must_use]
    pub fn encoded(&self) -> &[u8] {
        &self.encoded
    }

    /// The key's COSE algorithm: [`ES256`], [`EDDSA`] or [`RS256`].
    #[must_use]
    pub fn algorithm(&self) -> i64 {
        match self.key {
            Key::Es256(_) => ES256,
            Key::Ed25519(_) => EDDSA,
            Key::Rs256 { .. } => RS256,
        }
    }

    /// Whether `signature` is the key's signature of `message`: an ASN.1 DER ECDSA signature for
    /// ES256 (WebAuthn, section 6.5.6), as the algorithm defines it otherwise.
    #[must_use]
    pub fn verifies(&self, message: &[u8], signature: &[u8]) -> bool {
        match &self.key {
            Key::Es256(point) => ParsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, point)
                .is_ok_and(|key| key.verify_sig(message, signature).is_ok()),
            Key::Ed25519(x) => ParsedPublicKey::new(&ED25519, x)
                .is_ok_and(|key| key.verify_sig(message, signature).is_ok()),
            Key::Rs256 { n, e } => RsaPublicKeyComponents { n, e }
                .verify(&RSA_PKCS1_2048_8192_SHA256, message, signature)
                .is_ok(),
        }
    }
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::signature::{
        ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, Ed25519KeyPair, KeyPair as _,
    };

    use super::*;

    /// The COSE_Key of an ES256 key with the coordinates `x` and `y`, crv `curve`.
    fn ec2(curve: u8, x: &[u8], y: &[u8]) -> Vec<u8> {
        let mut key = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, curve, 0x21, 0x58, 0x20];
        key.extend(x);
        key.extend([0x22, 0x58, 0x20]);
        key.extend(y);
        key
    }

    /// A new P-256 key pair and the coordinates of its public key.
    fn p256() -> (EcdsaKeyPair, Vec<u8>, Vec<u8>) {
        let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_ASN1_SIGNING).unwrap();
        let point = pair.public_key().as_ref().to_vec();
        let (x, y) = point[1..].split_at(32);
        (pair, x.to_vec(), y.to_vec())
    }

    #[test]
    fn an_es256_key_verifies_its_own_signature_and_no_other() {
        let (pair, x, y) = p256();
        let key = CredentialPublicKey::from_encoded(&ec2(0x01, &x, &y)).unwrap();
        assert_eq!(key.algorithm(), ES256);
        let signature = pair.sign(&SystemRandom::new(), b"message").unwrap();

        assert!(key.verifies(b"message", signature.as_ref()));
        assert!(!key.verifies(b"messagf", signature.as_ref()));
    }

    #[test]
    fn refuses_an_ec2_key_off_its_curve_or_of_another_curve() {
        let (_, x, y) = p256();
        assert!(CredentialPublicKey::from_encoded(&ec2(0x01, &x, &y)).is_ok());

        let mut off_curve = y.clone();
        off_curve[31] ^= 1;
        assert_eq!(
            CredentialPublicKey::from_encoded(&ec2(0x01, &x, &off_curve)),
            Err(PublicKeyError::InvalidKey)
        );
        // crv 2 is P-384.
        assert_eq!(
            CredentialPublicKey::from_encoded(&ec2(0x02, &x, &y)),
            Err(PublicKeyError::UnsupportedAlgorithm)
        );
    }

    #[test]
    fn refuses_an_algorithm_other_than_the_three() {
        let (_, x, y) = p256();
        let mut es384 = ec2(0x01, &x, &y);
        // alg -35, ES384, in place of -7.
        es384[4] = 0x38;
        es384.insert(5, 0x22);
        assert_eq!(
            CredentialPublicKey::from_encoded(&es384),
            Err(PublicKeyError::UnsupportedAlgorithm)
        );
        // An Ed25519 key with alg -7.
        let mut okp = vec![0xa4, 0x01, 0x01, 0x03, 0x26, 0x20, 0x06, 0x21, 0x58, 0x20];
        okp.extend([7; 32]);
        assert_eq!(
            CredentialPublicKey::from_encoded(&okp),
            Err(PublicKeyError::UnsupportedAlgorithm)
        );
    }

    #[test]
    fn refuses_a_key_missing_a_parameter_or_not_a_map() {
        let (_, x, _) = p256();
        let mut no_y = vec![0xa4, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20];
        no_y.extend(&x);
        assert_eq!(
            CredentialPublicKey::from_encoded(&no_y),
            Err(PublicKeyError::Form)
        );
        assert_eq!(
            CredentialPublicKey::from_encoded(&[0x80]),
            Err(PublicKeyError::Form)
        );
        assert_eq!(
            CredentialPublicKey::from_encoded(&[0xa2, 0x01, 0x01, 0x01, 0x02]),
            Err(PublicKeyError::Cbor(CborError::DuplicateKey))
        );
    }

    /// The COSE_Key of an EdDSA key on Ed25519 whose `x` is `x`, of up to 255 bytes.
    fn okp(x: &[u8]) -> Vec<u8> {
        let mut key = vec![0xa4, 0x01, 0x01, 0x03, 0x27, 0x20, 0x06, 0x21, 0x58];
        key.push(u8::try_from(x.len()).unwrap());
        key.extend(x);
        key
    }

    #[test]
    fn refuses_an_ed25519_x_that_is_not_32_bytes() {
        let pair = Ed25519KeyPair::generate().unwrap();
        let x = pair.public_key().as_ref();
        assert_eq!(
            CredentialPublicKey::from_encoded(&okp(x)).map(|key| key.algorithm()),
            Ok(EDDSA)
        );
        // The same key in a DER SubjectPublicKeyInfo (RFC 8410, section 4), 44 bytes.
        let der = [
            &[
                0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
            ][..],
            x,
        ]
        .concat();
        assert_eq!(
            CredentialPublicKey::from_encoded(&okp(&der)),
            Err(PublicKeyError::InvalidKey)
        );
        assert_eq!(
            CredentialPublicKey::from_encoded(&okp(&x[..31])),
            Err(PublicKeyError::InvalidKey)
        );
    }

    #[test]
    fn refuses_an_rsa_modulus_shorter_than_2048_bits_and_takes_one_of_2048() {
        let rsa = |modulus: usize| {
            let mut key = vec![0xa4, 0x01, 0x03, 0x03, 0x39, 0x01, 0x00, 0x20, 0x59];
            key.extend(u16::try_from(modulus).unwrap().to_be_bytes());
            key.push(0xc1);
            key.extend(vec![0x5b; modulus - 1]);
            key.extend([0x21, 0x43, 0x01, 0x00, 0x01]);
            key
        };
        assert_eq!(
            CredentialPublicKey::from_encoded(&rsa(256)).map(|key| key.algorithm()),
            Ok(RS256)
        );
        assert_eq!(
            CredentialPublicKey::from_encoded(&rsa(255)),
            Err(PublicKeyError::InvalidKey)
        );
    }
}
