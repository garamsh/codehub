//! A token endpoint of the client credentials grant that runs inside a test and authenticates a
//! client by `private_key_jwt` alone (RFC 7523 as updated by RFC 10070), so that no client of the
//! test services holds a shared secret (ADR 0124).
//!
//! The endpoint makes its key in memory when it starts and holds one client per organisation: the
//! client id is its template with the organisation in place of `{organisation}`. It issues a token
//! only for an assertion that its key signed, whose `typ` is `client-authentication+jwt`, whose
//! `iss` and `sub` are the client id the request names, whose `aud` is the endpoint's issuer
//! identifier, whose `exp` has not passed and whose `jti` it has not seen before; any other request
//! is refused as `invalid_client`, and the reason is kept for the test to read.

use std::collections::HashSet;
use std::path::Path;
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Form, Json, Router};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use jwt_signer::{FileSigner, Signer};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

/// The placeholder of the client id template that the organisation replaces.
const ORGANISATION: &str = "{organisation}";

/// The `typ` header of a client authentication assertion (RFC 10070).
const ASSERTION_TYPE: &str = "client-authentication+jwt";

/// The `client_assertion_type` of an assertion signed by the client (RFC 7523 §2.2).
const CLIENT_ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";

/// How long an issued token is valid, in seconds.
const TOKEN_LIFETIME: u64 = 300;

/// A fresh P-256 key as a PEM `PRIVATE KEY` (PKCS#8) block, made in memory.
///
/// # Panics
///
/// Panics if no key can be generated.
#[must_use]
pub fn signing_key() -> Vec<u8> {
    let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
    let der = pair.to_pkcs8v1().unwrap();
    pem::encode(&pem::Pem::new("PRIVATE KEY", der.as_ref().to_vec())).into_bytes()
}

/// A signer of the PEM PKCS#8 key `key`, named by its thumbprint.
///
/// # Panics
///
/// Panics if `key` is not such a key.
#[must_use]
pub fn signer(key: &[u8]) -> Arc<dyn Signer> {
    Arc::new(FileSigner::new(key, None).unwrap())
}

/// The members of a token request the endpoint reads.
#[derive(Deserialize)]
struct TokenRequest {
    grant_type: String,
    client_id: Option<String>,
    client_assertion_type: Option<String>,
    client_assertion: Option<String>,
}

/// The claims of an assertion the endpoint checks. `aud` is read as one string, the form the
/// client sends it in (RFC 10070).
#[derive(Deserialize)]
struct Claims {
    iss: Option<String>,
    sub: Option<String>,
    aud: Option<String>,
    exp: Option<u64>,
    jti: Option<String>,
}

/// What the endpoint holds and has seen.
struct Shared {
    /// The client id template's text before and after the organisation.
    client_id: (String, String),
    issuer: String,
    /// The public key of the clients, the algorithm it verifies and its name.
    key: (DecodingKey, Algorithm, String),
    seen: Mutex<HashSet<String>>,
    issued: AtomicUsize,
    refusals: Mutex<Vec<String>>,
}

impl Shared {
    /// Whether `client_id` is the client of an organisation.
    fn holds(&self, client_id: &str) -> bool {
        let (before, after) = &self.client_id;
        client_id
            .strip_prefix(before.as_str())
            .and_then(|rest| rest.strip_suffix(after.as_str()))
            .is_some_and(|organisation| !organisation.is_empty())
    }

    /// Why the request authenticates no client, or nothing where it authenticates one.
    fn check(&self, request: &TokenRequest) -> Result<(), String> {
        if request.client_assertion_type.as_deref() != Some(CLIENT_ASSERTION_TYPE) {
            return Err("client_assertion_type".to_owned());
        }
        let (Some(client_id), Some(assertion)) = (&request.client_id, &request.client_assertion)
        else {
            return Err("no client_id or client_assertion".to_owned());
        };
        if !self.holds(client_id) {
            return Err(format!("client_id {client_id}"));
        }
        let header =
            jsonwebtoken::decode_header(assertion).map_err(|error| format!("header: {error}"))?;
        if header.typ.as_deref() != Some(ASSERTION_TYPE) {
            return Err("typ".to_owned());
        }
        let (key, algorithm, kid) = &self.key;
        if header.kid.as_deref() != Some(kid.as_str()) {
            return Err("kid".to_owned());
        }
        // The signature alone is checked here, and each claim below, so that a refusal names it.
        let mut validation = Validation::new(*algorithm);
        validation.required_spec_claims.clear();
        validation.validate_exp = false;
        validation.validate_aud = false;
        let claims = jsonwebtoken::decode::<Claims>(assertion, key, &validation)
            .map_err(|_| "signature".to_owned())?
            .claims;
        for (name, value) in [("iss", &claims.iss), ("sub", &claims.sub)] {
            if value.as_deref() != Some(client_id.as_str()) {
                return Err(name.to_owned());
            }
        }
        if claims.aud.as_deref() != Some(self.issuer.as_str()) {
            return Err("aud".to_owned());
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_secs();
        if claims.exp.is_none_or(|exp| exp <= now) {
            return Err("exp".to_owned());
        }
        let jti = claims
            .jti
            .filter(|jti| !jti.is_empty())
            .ok_or_else(|| "no jti".to_owned())?;
        if !self
            .seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(jti)
        {
            return Err("jti reused".to_owned());
        }
        Ok(())
    }
}

async fn token(
    State(shared): State<Arc<Shared>>,
    Form(request): Form<TokenRequest>,
) -> (StatusCode, Json<Value>) {
    if request.grant_type != "client_credentials" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "unsupported_grant_type"})),
        );
    }
    if let Err(reason) = shared.check(&request) {
        shared
            .refusals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(reason);
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "invalid_client"})),
        );
    }
    let number = shared.issued.fetch_add(1, Ordering::SeqCst) + 1;
    (
        StatusCode::OK,
        Json(json!({
            "access_token": format!("token-{number}"),
            "token_type": "Bearer",
            "expires_in": TOKEN_LIFETIME,
        })),
    )
}

/// A started token endpoint, stopped when dropped.
pub struct TokenEndpoint {
    url: String,
    client_id_template: String,
    key: Vec<u8>,
    shared: Arc<Shared>,
    served: JoinHandle<()>,
}

impl TokenEndpoint {
    /// Starts an endpoint on the loopback address, holding the client `client_id_template` names
    /// for each organisation.
    ///
    /// # Panics
    ///
    /// Panics if the template has no `{organisation}` or the endpoint cannot listen.
    pub async fn start(client_id_template: &str) -> Self {
        let (before, after) = client_id_template
            .split_once(ORGANISATION)
            .expect("the client id template names the organisation");
        let key = signing_key();
        let jwk = signer(&key)
            .public_keys()
            .await
            .unwrap()
            .keys
            .pop()
            .unwrap();
        let algorithm = Algorithm::from_str(&jwk.alg).unwrap();
        let kid = jwk.kid.clone();
        let jwk: jsonwebtoken::jwk::Jwk =
            serde_json::from_value(serde_json::to_value(&jwk).unwrap()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let shared = Arc::new(Shared {
            client_id: (before.to_owned(), after.to_owned()),
            issuer: origin.clone(),
            key: (DecodingKey::from_jwk(&jwk).unwrap(), algorithm, kid),
            seen: Mutex::new(HashSet::new()),
            issued: AtomicUsize::new(0),
            refusals: Mutex::new(Vec::new()),
        });
        let router = Router::new()
            .route("/token", post(token))
            .with_state(Arc::clone(&shared));
        let served = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            url: format!("{origin}/token"),
            client_id_template: client_id_template.to_owned(),
            key,
            shared,
            served,
        }
    }

    /// The token endpoint's URL.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The issuer identifier of the endpoint's server, which an assertion's `aud` names.
    #[must_use]
    pub fn issuer(&self) -> &str {
        &self.shared.issuer
    }

    /// The client id template the endpoint was started with.
    #[must_use]
    pub fn client_id_template(&self) -> &str {
        &self.client_id_template
    }

    /// The private key of the clients the endpoint holds, as a PEM PKCS#8 block.
    #[must_use]
    pub fn key(&self) -> &[u8] {
        &self.key
    }

    /// A signer of the clients' key.
    #[must_use]
    pub fn signer(&self) -> Arc<dyn Signer> {
        signer(&self.key)
    }

    /// How many tokens the endpoint has issued.
    #[must_use]
    pub fn issued(&self) -> usize {
        self.shared.issued.load(Ordering::SeqCst)
    }

    /// Why each refused request was refused, in order.
    #[must_use]
    pub fn refusals(&self) -> Vec<String> {
        self.shared
            .refusals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The settings that have `codehub`'s AuthZEN client obtain its tokens here by
    /// `private_key_jwt`, the key being written to `key_file`, as environment variables.
    ///
    /// # Panics
    ///
    /// Panics if the key cannot be written or the path is not UTF-8.
    #[must_use]
    pub fn authzen_settings(&self, key_file: &Path) -> Vec<(&'static str, String)> {
        std::fs::write(key_file, &self.key).unwrap();
        vec![
            ("CODEHUB_AUTHZEN_TOKEN_ENDPOINT", self.url.clone()),
            (
                "CODEHUB_AUTHZEN_CLIENT_AUTHENTICATION",
                "private-key-jwt".to_owned(),
            ),
            ("CODEHUB_AUTHZEN_CLIENT_ID", self.client_id_template.clone()),
            (
                "CODEHUB_AUTHZEN_KEY_FILE",
                key_file.to_str().unwrap().to_owned(),
            ),
            ("CODEHUB_AUTHZEN_ISSUER", self.shared.issuer.clone()),
        ]
    }
}

impl Drop for TokenEndpoint {
    fn drop(&mut self) {
        self.served.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEMPLATE: &str = "codehub-{organisation}";

    fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    /// The claims of a valid assertion of `client_id` for `endpoint`, with the `jti` `jti`.
    fn claims(endpoint: &TokenEndpoint, client_id: &str, jti: &str) -> Value {
        json!({
            "iss": client_id,
            "sub": client_id,
            "aud": endpoint.issuer(),
            "iat": now(),
            "exp": now() + 30,
            "jti": jti,
        })
    }

    /// The status of a token request of `client_id` with `assertion`, and the token issued.
    async fn ask(endpoint: &TokenEndpoint, client_id: &str, assertion: &str) -> (u16, Value) {
        let response = reqwest::Client::new()
            .post(endpoint.url())
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_id", client_id),
                ("client_assertion_type", CLIENT_ASSERTION_TYPE),
                ("client_assertion", assertion),
            ])
            .send()
            .await
            .unwrap();
        (response.status().as_u16(), response.json().await.unwrap())
    }

    async fn signed(signer: &dyn Signer, typ: &str, claims: &Value) -> String {
        signer.sign(typ, claims).await.unwrap()
    }

    #[tokio::test]
    async fn issues_a_token_for_an_assertion_signed_with_its_key() {
        let endpoint = TokenEndpoint::start(TEMPLATE).await;
        let assertion = signed(
            endpoint.signer().as_ref(),
            ASSERTION_TYPE,
            &claims(&endpoint, "codehub-acme", "one"),
        )
        .await;

        let (status, answer) = ask(&endpoint, "codehub-acme", &assertion).await;

        assert_eq!(status, 200, "{answer} {:?}", endpoint.refusals());
        assert_eq!(answer["token_type"], "Bearer");
        assert!(answer["access_token"].is_string(), "{answer}");
        assert_eq!(endpoint.issued(), 1);
    }

    #[tokio::test]
    async fn refuses_an_assertion_signed_with_another_key() {
        let endpoint = TokenEndpoint::start(TEMPLATE).await;
        let other = signer(&signing_key());
        // The same kid as the endpoint's key, so that only the signature differs.
        let assertion = signed(
            other.as_ref(),
            ASSERTION_TYPE,
            &claims(&endpoint, "codehub-acme", "one"),
        )
        .await;
        let (header, rest) = assertion.split_once('.').unwrap();
        let held = signed(
            endpoint.signer().as_ref(),
            ASSERTION_TYPE,
            &claims(&endpoint, "codehub-acme", "two"),
        )
        .await;
        let forged = format!("{}.{rest}", held.split_once('.').unwrap().0);
        assert_ne!(header, held.split_once('.').unwrap().0);

        for (assertion, reason) in [(assertion, "kid"), (forged, "signature")] {
            let (status, answer) = ask(&endpoint, "codehub-acme", &assertion).await;
            assert_eq!(status, 401, "{answer}");
            assert_eq!(answer["error"], "invalid_client");
            assert_eq!(endpoint.refusals().last().map(String::as_str), Some(reason));
        }
        assert_eq!(endpoint.issued(), 0);
    }

    #[tokio::test]
    async fn refuses_an_assertion_whose_claims_are_not_the_clients() {
        let endpoint = TokenEndpoint::start(TEMPLATE).await;
        let key = endpoint.signer();
        let valid = claims(&endpoint, "codehub-acme", "control");
        let with = |name: &str, value: Value| {
            let mut changed = claims(&endpoint, "codehub-acme", name);
            changed[name] = value;
            changed
        };
        let cases = [
            (
                "iss",
                with("iss", json!("codehub-beta")),
                "codehub-acme",
                "iss",
            ),
            (
                "sub",
                with("sub", json!("codehub-beta")),
                "codehub-acme",
                "sub",
            ),
            (
                "aud",
                with("aud", json!("http://other.test")),
                "codehub-acme",
                "aud",
            ),
            ("exp", with("exp", json!(now() - 1)), "codehub-acme", "exp"),
            (
                "a client of no organisation",
                claims(&endpoint, "codehub-", "empty"),
                "codehub-",
                "client_id codehub-",
            ),
        ];

        // The control: an assertion that differs from each case in that one claim gets a token.
        let control = signed(key.as_ref(), ASSERTION_TYPE, &valid).await;
        assert_eq!(ask(&endpoint, "codehub-acme", &control).await.0, 200);

        for (case, claims, client_id, reason) in cases {
            let assertion = signed(key.as_ref(), ASSERTION_TYPE, &claims).await;
            let (status, answer) = ask(&endpoint, client_id, &assertion).await;
            assert_eq!(status, 401, "{case}: {answer}");
            assert_eq!(
                endpoint.refusals().last().map(String::as_str),
                Some(reason),
                "{case}"
            );
        }
        let untyped = signed(
            key.as_ref(),
            "JWT",
            &claims(&endpoint, "codehub-acme", "typ"),
        )
        .await;
        assert_eq!(ask(&endpoint, "codehub-acme", &untyped).await.0, 401);
        assert_eq!(endpoint.refusals().last().map(String::as_str), Some("typ"));
        assert_eq!(endpoint.issued(), 1);
    }

    #[tokio::test]
    async fn refuses_an_assertion_whose_jti_it_has_seen() {
        let endpoint = TokenEndpoint::start(TEMPLATE).await;
        let key = endpoint.signer();
        let first = signed(
            key.as_ref(),
            ASSERTION_TYPE,
            &claims(&endpoint, "codehub-acme", "once"),
        )
        .await;
        let again = signed(
            key.as_ref(),
            ASSERTION_TYPE,
            &claims(&endpoint, "codehub-acme", "once"),
        )
        .await;

        assert_eq!(ask(&endpoint, "codehub-acme", &first).await.0, 200);
        assert_eq!(ask(&endpoint, "codehub-acme", &again).await.0, 401);
        assert_eq!(
            endpoint.refusals().last().map(String::as_str),
            Some("jti reused")
        );
        // The same assertion sent again is refused the same way.
        assert_eq!(ask(&endpoint, "codehub-acme", &first).await.0, 401);
        assert_eq!(endpoint.issued(), 1);
    }
}
