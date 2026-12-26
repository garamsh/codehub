//! The signer of a key held in a PEM file.

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _, RSA_PKCS1_SHA256, RsaKeyPair,
};

use crate::jwk::Key;
use crate::{Algorithm, JwkSet, Signer, SigningError, compact, signing_input};

/// The PEM label of a PKCS#8 private key.
const PKCS8_LABEL: &str = "PRIVATE KEY";

/// Signs with a PKCS#8 key read from a PEM file: RS256 for RSA, ES256 for P-256.
pub struct FileSigner {
    pair: Pair,
    key: Key,
    random: SystemRandom,
}

enum Pair {
    Rsa(RsaKeyPair),
    Es(EcdsaKeyPair),
}

impl FileSigner {
    /// The signer of the PEM PKCS#8 key `pem`, named by `kid` where given and else by its
    /// thumbprint.
    ///
    /// # Errors
    ///
    /// [`SigningError`] where `pem` is not a PKCS#8 RSA or P-256 key.
    pub fn new(pem: &[u8], kid: Option<&str>) -> Result<Self, SigningError> {
        let block = pem::parse(pem).map_err(|_| SigningError::new("the key is not PEM"))?;
        if block.tag() != PKCS8_LABEL {
            return Err(SigningError::new(format!(
                "the key is labelled {}, not {PKCS8_LABEL} (PKCS#8)",
                block.tag()
            )));
        }
        let der = block.contents();
        let (pair, key) =
            if let Ok(pair) = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, der) {
                let key = Key::p256(pair.public_key().as_ref(), kid)?;
                (Pair::Es(pair), key)
            } else {
                let pair = RsaKeyPair::from_pkcs8(der).map_err(|_| {
                    SigningError::new("the key is neither RSA of 2048 bits or more nor P-256")
                })?;
                let key = Key::rsa(pair.public_key(), kid);
                (Pair::Rsa(pair), key)
            };
        Ok(Self {
            pair,
            key,
            random: SystemRandom::new(),
        })
    }

    /// The algorithm the key signs with: RS256 for RSA, ES256 for P-256.
    #[must_use]
    pub fn algorithm(&self) -> Algorithm {
        self.key.algorithm
    }
}

#[async_trait::async_trait]
impl Signer for FileSigner {
    async fn sign(&self, typ: &str, claims: &serde_json::Value) -> Result<String, SigningError> {
        let input = signing_input(self.key.algorithm, self.key.kid(), typ, claims)?;
        let signature = match &self.pair {
            Pair::Rsa(pair) => {
                let mut signature = vec![0; pair.public_modulus_len()];
                pair.sign(
                    &RSA_PKCS1_SHA256,
                    &self.random,
                    input.as_bytes(),
                    &mut signature,
                )
                .map_err(|_| SigningError::new("the RSA key did not sign"))?;
                signature
            }
            Pair::Es(pair) => pair
                .sign(&self.random, input.as_bytes())
                .map_err(|_| SigningError::new("the P-256 key did not sign"))?
                .as_ref()
                .to_vec(),
        };
        Ok(compact(&input, &signature))
    }

    async fn public_keys(&self) -> Result<JwkSet, SigningError> {
        Ok(JwkSet {
            keys: vec![self.key.jwk.clone()],
        })
    }
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::encoding::AsDer as _;
    use aws_lc_rs::rsa::KeySize;
    use jsonwebtoken::{DecodingKey, Validation};

    use super::*;

    fn pem(der: &[u8]) -> Vec<u8> {
        pem::encode(&pem::Pem::new(PKCS8_LABEL, der.to_vec())).into_bytes()
    }

    fn p256() -> Vec<u8> {
        let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
        pem(pair.to_pkcs8v1().unwrap().as_ref())
    }

    fn rsa() -> Vec<u8> {
        let pair = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
        pem(pair.as_der().unwrap().as_ref())
    }

    /// The claims of `token` as jsonwebtoken reads them with the signer's only public key.
    async fn verified(
        signer: &FileSigner,
        token: &str,
        algorithm: jsonwebtoken::Algorithm,
    ) -> serde_json::Value {
        let keys = signer.public_keys().await.unwrap();
        assert_eq!(keys.keys.len(), 1);
        let jwk: jsonwebtoken::jwk::Jwk =
            serde_json::from_value(serde_json::to_value(keys.keys.first().unwrap()).unwrap())
                .unwrap();
        let mut validation = Validation::new(algorithm);
        validation.required_spec_claims.clear();
        validation.validate_exp = false;
        let header = jsonwebtoken::decode_header(token).unwrap();
        assert_eq!(header.kid.as_deref(), jwk.common.key_id.as_deref());
        jsonwebtoken::decode::<serde_json::Value>(
            token,
            &DecodingKey::from_jwk(&jwk).unwrap(),
            &validation,
        )
        .unwrap()
        .claims
    }

    #[tokio::test]
    async fn follows_the_algorithm_of_the_key() {
        let claims = serde_json::json!({ "sub": "s" });
        for (pem, algorithm, named) in [
            (p256(), jsonwebtoken::Algorithm::ES256, Algorithm::Es256),
            (rsa(), jsonwebtoken::Algorithm::RS256, Algorithm::Rs256),
        ] {
            let signer = FileSigner::new(&pem, None).unwrap();
            let token = signer.sign("t", &claims).await.unwrap();

            assert_eq!(signer.algorithm(), named);
            assert_eq!(verified(&signer, &token, algorithm).await, claims);
        }
    }

    #[tokio::test]
    async fn a_named_key_signs_under_its_name() {
        let signer = FileSigner::new(&p256(), Some("k1")).unwrap();
        let token = signer.sign("t", &serde_json::json!({})).await.unwrap();

        assert_eq!(
            jsonwebtoken::decode_header(&token).unwrap().kid.as_deref(),
            Some("k1")
        );
        assert_eq!(
            signer
                .public_keys()
                .await
                .unwrap()
                .keys
                .first()
                .map(|key| key.kid.as_str()),
            Some("k1")
        );
    }

    #[test]
    fn refuses_a_key_that_is_not_pem_pkcs8() {
        let key = p256();
        let sec1 = String::from_utf8(key.clone())
            .unwrap()
            .replace("PRIVATE KEY", "EC PRIVATE KEY");

        // The control: the same key, labelled PKCS#8, is read.
        assert!(FileSigner::new(&key, None).is_ok());
        assert!(FileSigner::new(sec1.as_bytes(), None).is_err());
        assert!(FileSigner::new(b"not a key", None).is_err());
    }
}
