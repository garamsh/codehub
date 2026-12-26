//! The provider's tokens written as JWTs and signed by a [`Signer`].

use std::sync::Arc;

use jwt_signer::Signer;
use login::domain::provider::grant::{AccessTokenClaims, IdTokenClaims};
use login::port::driven::provider::token_signing::{SigningError, TokenSigning};
use serde_json::{Map, Value, json};

/// The `typ` of an access token's header (RFC 9068, section 2.1).
pub const ACCESS_TOKEN_TYPE: &str = "at+jwt";

/// The `typ` of an ID token's header, which tells it from an access token (RFC 8725, section
/// 3.11).
pub const ID_TOKEN_TYPE: &str = "JWT";

/// Signs the provider's tokens through `jwt-signer`.
pub struct JwtTokenSigning {
    signer: Arc<dyn Signer>,
}

impl JwtTokenSigning {
    /// Signs with `signer`, which holds the login module's own key.
    #[must_use]
    pub fn new(signer: Arc<dyn Signer>) -> Self {
        Self { signer }
    }
}

/// The JWT claims set of `claims`: `aud` is one string, and `scope` is left out where empty.
fn access_claims_set(claims: &AccessTokenClaims) -> Value {
    let mut set = Map::new();
    set.insert("iss".to_owned(), json!(claims.issuer.as_str()));
    set.insert("sub".to_owned(), json!(claims.subject.to_string()));
    set.insert("aud".to_owned(), json!(claims.audience.as_str()));
    set.insert("client_id".to_owned(), json!(claims.client_id.as_str()));
    if !claims.scope.is_empty() {
        set.insert("scope".to_owned(), json!(claims.scope.to_string()));
    }
    set.insert("iat".to_owned(), json!(claims.issued_at));
    set.insert("exp".to_owned(), json!(claims.expires_at));
    set.insert("jti".to_owned(), json!(claims.token_id));
    Value::Object(set)
}

/// The JWT claims set of `claims`: `aud` is one string, the client's id, and what the approval did
/// not give is left out.
fn id_claims_set(claims: &IdTokenClaims) -> Value {
    let mut set = Map::new();
    set.insert("iss".to_owned(), json!(claims.issuer.as_str()));
    set.insert("sub".to_owned(), json!(claims.subject.to_string()));
    set.insert("aud".to_owned(), json!(claims.client_id.as_str()));
    set.insert("iat".to_owned(), json!(claims.issued_at));
    set.insert("exp".to_owned(), json!(claims.expires_at));
    if let Some(nonce) = &claims.nonce {
        set.insert("nonce".to_owned(), json!(nonce));
    }
    if let Some(authenticated_at) = claims.authenticated_at {
        set.insert("auth_time".to_owned(), json!(authenticated_at));
    }
    if let Some(name) = &claims.name {
        set.insert("name".to_owned(), json!(name.as_str()));
    }
    Value::Object(set)
}

#[async_trait::async_trait]
impl TokenSigning for JwtTokenSigning {
    async fn sign_access_token(&self, claims: &AccessTokenClaims) -> Result<String, SigningError> {
        self.signer
            .sign(ACCESS_TOKEN_TYPE, &access_claims_set(claims))
            .await
            .map_err(|error| SigningError::Unavailable(error.to_string()))
    }

    async fn sign_id_token(&self, claims: &IdTokenClaims) -> Result<String, SigningError> {
        self.signer
            .sign(ID_TOKEN_TYPE, &id_claims_set(claims))
            .await
            .map_err(|error| SigningError::Unavailable(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use jwt_signer::{JwkSet, SigningError as SignerError};
    use login::domain::provider::id::{ID_RANDOM_BYTES, Subject};

    use super::*;

    /// A signer that keeps what it was asked to sign and answers its JSON, or refuses.
    #[derive(Default)]
    struct Kept {
        signed: Mutex<Vec<(String, Value)>>,
        refuse: bool,
    }

    impl Kept {
        fn keep(&self, typ: &str, claims: &Value) -> Result<String, SignerError> {
            if self.refuse {
                return Err(SignerError::new("the key is out of reach"));
            }
            self.signed
                .lock()
                .unwrap()
                .push((typ.to_owned(), claims.clone()));
            Ok(claims.to_string())
        }
    }

    #[async_trait::async_trait]
    impl Signer for Kept {
        async fn sign(&self, typ: &str, claims: &Value) -> Result<String, SignerError> {
            self.keep(typ, claims)
        }

        async fn public_keys(&self) -> Result<JwkSet, SignerError> {
            Ok(JwkSet::default())
        }
    }

    fn claims(scope: &str) -> AccessTokenClaims {
        AccessTokenClaims {
            issuer: "https://login.example.com".parse().unwrap(),
            subject: Subject::new_v7(0x0193_c0ff_ee00, [0xff; ID_RANDOM_BYTES]),
            audience: "codehub".parse().unwrap(),
            client_id: "ch".parse().unwrap(),
            scope: scope.parse().unwrap(),
            issued_at: 1_800_000_000,
            expires_at: 1_800_003_600,
            token_id: "jti-1".to_owned(),
        }
    }

    #[tokio::test]
    async fn signs_an_at_jwt_whose_one_audience_is_codehubs() {
        let signer = Arc::new(Kept::default());
        let signing = JwtTokenSigning::new(signer.clone());

        signing.sign_access_token(&claims("openid")).await.unwrap();

        let signed = signer.signed.lock().unwrap().clone();
        assert_eq!(
            signed,
            vec![(
                "at+jwt".to_owned(),
                json!({
                    "iss": "https://login.example.com",
                    "sub": "0193c0ff-ee00-7fff-bfff-ffffffffffff",
                    "aud": "codehub",
                    "client_id": "ch",
                    "scope": "openid",
                    "iat": 1_800_000_000,
                    "exp": 1_800_003_600,
                    "jti": "jti-1",
                })
            )]
        );
    }

    #[tokio::test]
    async fn signs_an_id_token_for_the_client_alone_with_only_what_the_approval_gave() {
        let signer = Arc::new(Kept::default());
        let signing = JwtTokenSigning::new(signer.clone());
        let bare = IdTokenClaims {
            issuer: "https://login.example.com".parse().unwrap(),
            subject: Subject::new_v7(0x0193_c0ff_ee00, [0xff; ID_RANDOM_BYTES]),
            client_id: "codehub-web".parse().unwrap(),
            issued_at: 1_800_000_000,
            expires_at: 1_800_003_600,
            nonce: None,
            authenticated_at: None,
            name: None,
        };
        let full = IdTokenClaims {
            nonce: Some("n-1".to_owned()),
            authenticated_at: Some(1_799_999_000),
            name: Some("Ada".parse().unwrap()),
            ..bare.clone()
        };

        signing.sign_id_token(&full).await.unwrap();
        signing.sign_id_token(&bare).await.unwrap();

        let signed = signer.signed.lock().unwrap().clone();
        assert_eq!(
            signed,
            vec![
                (
                    "JWT".to_owned(),
                    json!({
                        "iss": "https://login.example.com",
                        "sub": "0193c0ff-ee00-7fff-bfff-ffffffffffff",
                        "aud": "codehub-web",
                        "iat": 1_800_000_000,
                        "exp": 1_800_003_600,
                        "nonce": "n-1",
                        "auth_time": 1_799_999_000,
                        "name": "Ada",
                    })
                ),
                (
                    "JWT".to_owned(),
                    json!({
                        "iss": "https://login.example.com",
                        "sub": "0193c0ff-ee00-7fff-bfff-ffffffffffff",
                        "aud": "codehub-web",
                        "iat": 1_800_000_000,
                        "exp": 1_800_003_600,
                    })
                )
            ]
        );
    }

    #[tokio::test]
    async fn leaves_out_an_empty_scope() {
        let signer = Arc::new(Kept::default());
        let signing = JwtTokenSigning::new(signer.clone());

        signing.sign_access_token(&claims("openid")).await.unwrap();
        signing.sign_access_token(&claims("")).await.unwrap();

        let signed = signer.signed.lock().unwrap().clone();
        let scopes: Vec<_> = signed
            .iter()
            .map(|(_, claims)| claims.get("scope").cloned())
            .collect();
        assert_eq!(scopes, vec![Some(json!("openid")), None]);
    }

    #[tokio::test]
    async fn a_signer_that_refuses_signs_nothing() {
        let signing = JwtTokenSigning::new(Arc::new(Kept {
            refuse: true,
            ..Kept::default()
        }));

        assert_eq!(
            signing.sign_access_token(&claims("openid")).await,
            Err(SigningError::Unavailable(
                "the key is out of reach".to_owned()
            ))
        );
    }
}
