//! Identity token issuance as a JWT with the claims of ADR 0094, signed by the job token key.

use std::fmt;
use std::sync::Arc;

use app::port::driven::checks::identity_token_issuance::{
    IdentityClaims, IdentityTokenIssuance, IdentityTokenIssuanceError,
};
use jwt_signer::Signer;

/// Signs check jobs' identity tokens as the issuer `issuer`, the server's URL.
pub struct JwtIdentityTokenIssuance {
    signer: Arc<dyn Signer>,
    issuer: String,
}

impl fmt::Debug for JwtIdentityTokenIssuance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JwtIdentityTokenIssuance")
            .field("issuer", &self.issuer)
            .finish_non_exhaustive()
    }
}

impl JwtIdentityTokenIssuance {
    /// Tokens signed by `signer`, naming `issuer` as their `iss`.
    #[must_use]
    pub fn new(signer: Arc<dyn Signer>, issuer: String) -> Self {
        Self { signer, issuer }
    }
}

#[async_trait::async_trait]
impl IdentityTokenIssuance for JwtIdentityTokenIssuance {
    async fn issue(&self, claims: &IdentityClaims) -> Result<String, IdentityTokenIssuanceError> {
        let check = claims.check.to_string();
        // A name holds no `@`, and a repository's identifier is never another's, so a repository
        // made again under a purged one's name has a `sub` of its own (ADR 0122).
        let subject = format!(
            "repo:{}/{}@{}:ref:{}:check:{check}",
            claims.organisation,
            claims.repository,
            claims.repository_id.value(),
            claims.reference
        );
        let body = serde_json::json!({
            "iss": self.issuer,
            "aud": claims.audience,
            "sub": subject,
            "org": claims.organisation.as_str(),
            "repo": claims.repository.as_str(),
            "repository_id": claims.repository_id.value(),
            "ref": claims.reference,
            "check": check,
            "job_id": claims.job.value(),
            "attempt": claims.attempt,
            "trusted": claims.trusted,
            "iat": claims.issued_at,
            "exp": claims.expires_at,
        });
        self.signer
            .sign("JWT", &body)
            .await
            .map_err(|error| IdentityTokenIssuanceError::Backend(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use app::domain::checks::check::CheckId;
    use app::domain::checks::job::JobId;
    use app::domain::organisation::repository::RepositoryId;
    use app::domain::store::path::Path;
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
    use base64::Engine as _;
    use jsonwebtoken::{DecodingKey, Validation};
    use jwt_signer::{FileSigner, JwkSet, SigningError};

    use super::*;

    fn signer() -> Arc<dyn Signer> {
        let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
        let body = base64::engine::general_purpose::STANDARD.encode(pair.to_pkcs8v1().unwrap());
        let pem = format!("-----BEGIN PRIVATE KEY-----\n{body}\n-----END PRIVATE KEY-----\n");
        Arc::new(FileSigner::new(pem.as_bytes(), None).unwrap())
    }

    fn claims() -> IdentityClaims {
        IdentityClaims {
            audience: "sts.example.com".to_owned(),
            organisation: "acme".parse().unwrap(),
            repository: "web".parse().unwrap(),
            repository_id: RepositoryId::new(7),
            reference: "main".to_owned(),
            check: CheckId {
                folder: "app".parse::<Path>().unwrap().into(),
                name: "deploy".parse().unwrap(),
            },
            job: JobId::new(42),
            attempt: 2,
            trusted: true,
            issued_at: 1_000,
            expires_at: 1_300,
        }
    }

    #[tokio::test]
    async fn signs_the_claims_of_adr_0094_with_the_signers_key() {
        let signer = signer();
        let issuance = JwtIdentityTokenIssuance::new(
            Arc::clone(&signer),
            "https://codehub.example.com".to_owned(),
        );

        let token = issuance.issue(&claims()).await.unwrap();

        let keys = signer.public_keys().await.unwrap();
        let jwk: jsonwebtoken::jwk::Jwk =
            serde_json::from_value(serde_json::to_value(keys.keys.first().unwrap()).unwrap())
                .unwrap();
        let header = jsonwebtoken::decode_header(&token).unwrap();
        assert_eq!(header.typ.as_deref(), Some("JWT"));
        assert_eq!(header.kid, jwk.common.key_id);
        let mut validation = Validation::new(jsonwebtoken::Algorithm::ES256);
        validation.set_audience(&["sts.example.com"]);
        validation.set_issuer(&["https://codehub.example.com"]);
        validation.validate_exp = false;
        let read = jsonwebtoken::decode::<serde_json::Value>(
            &token,
            &DecodingKey::from_jwk(&jwk).unwrap(),
            &validation,
        )
        .unwrap()
        .claims;
        assert_eq!(
            read,
            serde_json::json!({
                "iss": "https://codehub.example.com",
                "aud": "sts.example.com",
                "sub": "repo:acme/web@7:ref:main:check:app:deploy",
                "org": "acme",
                "repo": "web",
                "repository_id": 7,
                "ref": "main",
                "check": "app:deploy",
                "job_id": 42,
                "attempt": 2,
                "trusted": true,
                "iat": 1_000,
                "exp": 1_300,
            })
        );
    }

    /// The claims of `token`, read without checking its signature.
    fn claims_of(token: &str) -> serde_json::Value {
        let body = token.split('.').nth(1).unwrap();
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(body)
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn a_repository_made_again_under_a_purged_ones_name_has_a_sub_of_its_own() {
        let issuance =
            JwtIdentityTokenIssuance::new(signer(), "https://codehub.example.com".to_owned());
        let purged = claims();
        let again = IdentityClaims {
            repository_id: RepositoryId::new(8),
            ..claims()
        };

        let purged = claims_of(&issuance.issue(&purged).await.unwrap());
        let again = claims_of(&issuance.issue(&again).await.unwrap());

        assert_eq!(
            (&purged["org"], &purged["repo"]),
            (&again["org"], &again["repo"])
        );
        assert_ne!(purged["sub"], again["sub"]);
        assert_eq!(again["sub"], "repo:acme/web@8:ref:main:check:app:deploy");
        assert_eq!(again["repository_id"], 8);
    }

    /// A signer whose key cannot be reached.
    struct Unreachable;

    #[async_trait::async_trait]
    impl Signer for Unreachable {
        async fn sign(&self, _: &str, _: &serde_json::Value) -> Result<String, SigningError> {
            Err(SigningError::new(
                "OpenBao transit/sign/codehub-job answered 503",
            ))
        }

        async fn public_keys(&self) -> Result<JwkSet, SigningError> {
            Err(SigningError::new(
                "OpenBao transit/keys/codehub-job answered 503",
            ))
        }
    }

    #[tokio::test]
    async fn a_signer_that_fails_issues_nothing() {
        let issuance = JwtIdentityTokenIssuance::new(
            Arc::new(Unreachable),
            "https://codehub.example.com".to_owned(),
        );

        assert_eq!(
            issuance.issue(&claims()).await,
            Err(IdentityTokenIssuanceError::Backend(
                "OpenBao transit/sign/codehub-job answered 503".to_owned()
            ))
        );
    }
}
