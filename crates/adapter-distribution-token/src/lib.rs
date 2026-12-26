//! Registry token issuance as an ES256 JWT, the token an image registry running the Docker
//! registry token authentication accepts (ADR 0053), signed by a key in a file or in OpenBao
//! Transit (ADR 0068).

use std::fmt;
use std::sync::Arc;

use app::port::driven::registry::registry_token_issuance::{
    GrantedEntry, IssuedToken, RegistryTokenIssuance, TokenIssuanceError,
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jwt_signer::{Algorithm, Signer};
use serde::{Deserialize, Serialize};

/// The `typ` of a registry token's header.
const TYP: &str = "JWT";

/// Signs registry tokens through a signer whose key must be P-256, so that each is ES256.
pub struct Es256RegistryTokenIssuance {
    signer: Arc<dyn Signer>,
    issuer: String,
}

impl fmt::Debug for Es256RegistryTokenIssuance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Es256RegistryTokenIssuance")
            .field("issuer", &self.issuer)
            .finish_non_exhaustive()
    }
}

impl Es256RegistryTokenIssuance {
    /// A signer through `signer`, naming itself `issuer` in each token's claims. A key that is not
    /// P-256 is refused at its first signing, since a Transit key is known only once read.
    #[must_use]
    pub fn new(signer: Arc<dyn Signer>, issuer: String) -> Self {
        Self { signer, issuer }
    }
}

/// One entry of the `access` claim.
#[derive(Serialize)]
struct Access<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    name: &'a str,
    actions: Vec<&'static str>,
}

#[derive(Serialize)]
struct Claims<'a> {
    iss: &'a str,
    sub: &'a str,
    aud: &'a str,
    iat: i64,
    nbf: i64,
    exp: i64,
    jti: String,
    access: Vec<Access<'a>>,
}

/// The part of a JWS header that says how it was signed.
#[derive(Deserialize)]
struct Signed {
    alg: String,
}

/// A random identifier for one token, 128 bits in hexadecimal.
fn jti() -> Result<String, TokenIssuanceError> {
    let mut bytes = [0_u8; 16];
    aws_lc_rs::rand::fill(&mut bytes)
        .map_err(|_| TokenIssuanceError::Backend("no random bytes for the token".to_owned()))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The `alg` of the compact JWS `token`'s header.
fn algorithm_of(token: &str) -> Result<String, TokenIssuanceError> {
    let unreadable = || TokenIssuanceError::Backend("the signer's token has no header".to_owned());
    let header = token.split('.').next().ok_or_else(unreadable)?;
    let header = URL_SAFE_NO_PAD.decode(header).map_err(|_| unreadable())?;
    let signed: Signed = serde_json::from_slice(&header).map_err(|_| unreadable())?;
    Ok(signed.alg)
}

#[async_trait::async_trait]
impl RegistryTokenIssuance for Es256RegistryTokenIssuance {
    async fn issue(
        &self,
        subject: &str,
        service: &str,
        entries: &[GrantedEntry],
        issued_at: i64,
        expires_at: i64,
    ) -> Result<IssuedToken, TokenIssuanceError> {
        let claims = Claims {
            iss: &self.issuer,
            sub: subject,
            aud: service,
            iat: issued_at,
            nbf: issued_at,
            exp: expires_at,
            jti: jti()?,
            access: entries
                .iter()
                .map(|entry| Access {
                    kind: &entry.kind,
                    name: &entry.name,
                    actions: entry.actions.iter().map(|action| action.as_str()).collect(),
                })
                .collect(),
        };
        let claims = serde_json::to_value(&claims)
            .map_err(|error| TokenIssuanceError::Backend(error.to_string()))?;
        let token = self
            .signer
            .sign(TYP, &claims)
            .await
            .map_err(|error| TokenIssuanceError::Backend(error.to_string()))?;
        // The registry verifies ES256 alone; a key of another type signs and is refused here.
        let algorithm = algorithm_of(&token)?;
        if algorithm != Algorithm::Es256.name() {
            return Err(TokenIssuanceError::Backend(format!(
                "the registry key signs {algorithm}, and a registry token is ES256: the key must \
                 be P-256"
            )));
        }
        Ok(IssuedToken {
            token,
            expires_in: u64::try_from(expires_at - issued_at).unwrap_or(0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use app::domain::registry::image::ImageAction;
    use aws_lc_rs::encoding::AsDer as _;
    use aws_lc_rs::rsa::KeySize;
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, RsaKeyPair};
    use jsonwebtoken::jwk::Jwk;
    use jsonwebtoken::{DecodingKey, Validation, decode, decode_header};
    use jwt_signer::FileSigner;
    use serde_json::{Value, json};

    fn entry(name: &str, actions: &[ImageAction]) -> GrantedEntry {
        GrantedEntry {
            kind: "repository".to_owned(),
            name: name.to_owned(),
            actions: actions.to_vec(),
        }
    }

    /// `der` as a PEM `PRIVATE KEY` block.
    fn pem_of(der: &[u8]) -> Vec<u8> {
        let body = base64::engine::general_purpose::STANDARD.encode(der);
        format!("-----BEGIN PRIVATE KEY-----\n{body}\n-----END PRIVATE KEY-----\n").into_bytes()
    }

    /// A signer of a fresh P-256 key named `kid-1`.
    fn p256() -> Arc<dyn Signer> {
        let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
        let pem = pem_of(pair.to_pkcs8v1().unwrap().as_ref());
        Arc::new(FileSigner::new(&pem, Some("kid-1")).unwrap())
    }

    /// A token issuance through `signer` and the key its tokens are verified with.
    async fn issuance(signer: Arc<dyn Signer>) -> (Es256RegistryTokenIssuance, DecodingKey) {
        let keys = signer.public_keys().await.unwrap();
        let jwk: Jwk =
            serde_json::from_value(serde_json::to_value(&keys.keys[0]).unwrap()).unwrap();
        let issuance = Es256RegistryTokenIssuance::new(signer, "codehub.test".to_owned());
        (issuance, DecodingKey::from_jwk(&jwk).unwrap())
    }

    fn validation() -> Validation {
        let mut validation = Validation::new(jsonwebtoken::Algorithm::ES256);
        validation.set_audience(&["registry.test"]);
        validation.set_issuer(&["codehub.test"]);
        validation.set_required_spec_claims(&["exp", "aud", "iss", "nbf"]);
        validation.validate_nbf = false;
        validation.validate_exp = false;
        validation
    }

    #[tokio::test]
    async fn signs_a_token_the_public_key_verifies_with_the_claims_it_was_given() {
        let (issuance, public) = issuance(p256()).await;
        let entries = [
            entry("acme/app/web", &[ImageAction::Pull, ImageAction::Push]),
            entry("acme/app/db", &[]),
        ];

        let issued = issuance
            .issue(
                "ada",
                "registry.test",
                &entries,
                1_700_000_000,
                1_700_000_300,
            )
            .await
            .unwrap();

        let header = decode_header(&issued.token).unwrap();
        assert_eq!(header.alg, jsonwebtoken::Algorithm::ES256);
        assert_eq!(header.typ.as_deref(), Some("JWT"));
        assert_eq!(header.kid.as_deref(), Some("kid-1"));
        let claims = decode::<Value>(&issued.token, &public, &validation())
            .unwrap()
            .claims;
        assert_eq!(claims["iss"], "codehub.test");
        assert_eq!(claims["sub"], "ada");
        assert_eq!(claims["aud"], "registry.test");
        assert_eq!(claims["iat"], 1_700_000_000);
        assert_eq!(claims["nbf"], 1_700_000_000);
        assert_eq!(claims["exp"], 1_700_000_300);
        assert_eq!(
            claims["access"],
            json!([
                {"type": "repository", "name": "acme/app/web", "actions": ["pull", "push"]},
                {"type": "repository", "name": "acme/app/db", "actions": []},
            ])
        );
        assert_eq!(issued.expires_in, 300);
    }

    #[tokio::test]
    async fn gives_each_token_its_own_identifier_and_no_other_key_verifies_it() {
        let (issuance, public) = issuance(p256()).await;
        let (_, stranger) = self::issuance(p256()).await;
        let issue = || issuance.issue("ada", "registry.test", &[], 0, 300);

        let first = issue().await.unwrap().token;
        let second = issue().await.unwrap().token;

        let jti = |token: &str| {
            decode::<Value>(token, &public, &validation())
                .unwrap()
                .claims["jti"]
                .clone()
        };
        assert_ne!(jti(&first), jti(&second));
        // Control: the key that signed verifies, a stranger's does not.
        assert!(decode::<Value>(&first, &stranger, &validation()).is_err());
    }

    #[tokio::test]
    async fn refuses_at_its_first_signing_a_key_that_is_not_p_256() {
        // An RSA key signs RS256, as a Transit key of the wrong type would: the first token is
        // refused, naming what the key signs and not the key.
        let rsa = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
        let pem = pem_of(rsa.as_der().unwrap().as_ref());
        let signer: Arc<dyn Signer> = Arc::new(FileSigner::new(&pem, Some("k")).unwrap());
        let refusing = Es256RegistryTokenIssuance::new(signer, "i".to_owned());
        let refused = refusing.issue("ada", "registry.test", &[], 0, 300).await;
        assert_eq!(
            refused.err(),
            Some(TokenIssuanceError::Backend(
                "the registry key signs RS256, and a registry token is ES256: the key must be \
                 P-256"
                    .to_owned()
            ))
        );
        // The control: a P-256 key's first token is issued.
        let (issuance, _) = issuance(p256()).await;
        assert!(
            issuance
                .issue("ada", "registry.test", &[], 0, 300)
                .await
                .is_ok()
        );
    }
}
