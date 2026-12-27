//! The Transit signer against a stand-in OpenBao on the loopback address, with keys generated
//! for each test.

use std::sync::{Arc, Mutex as StdMutex};

use aws_lc_rs::encoding::AsDer as _;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::KeySize;
use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _, RSA_PKCS1_SHA256, RsaKeyPair,
};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use jsonwebtoken::jwk::ThumbprintHash;
use jsonwebtoken::{DecodingKey, Validation};
use tokio::net::TcpListener;

use super::*;

const ROLE: &str = "codehub-transit";
const SERVICE_ACCOUNT_TOKEN: &str = "service-account-token";

enum Pair {
    Rsa(RsaKeyPair),
    Es(EcdsaKeyPair),
}

impl Pair {
    fn rsa() -> Self {
        Self::Rsa(RsaKeyPair::generate(KeySize::Rsa2048).unwrap())
    }

    fn es() -> Self {
        Self::Es(EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap())
    }

    fn public_pem(&self) -> String {
        let der = match self {
            Self::Rsa(pair) => pair.public_key().as_der().unwrap().as_ref().to_vec(),
            Self::Es(pair) => pair.public_key().as_der().unwrap().as_ref().to_vec(),
        };
        pem::encode(&pem::Pem::new("PUBLIC KEY", der))
    }

    /// The signature Transit answers, as the request's options ask for it.
    fn sign(&self, message: &[u8]) -> String {
        match self {
            Self::Rsa(pair) => {
                let mut signature = vec![0; pair.public_modulus_len()];
                pair.sign(
                    &RSA_PKCS1_SHA256,
                    &SystemRandom::new(),
                    message,
                    &mut signature,
                )
                .unwrap();
                STANDARD.encode(signature)
            }
            Self::Es(pair) => {
                URL_SAFE_NO_PAD.encode(pair.sign(&SystemRandom::new(), message).unwrap())
            }
        }
    }
}

/// A version of the stand-in's key: its number, how long ago it was made, and its pair.
struct Held {
    number: u64,
    age: Duration,
    pair: Pair,
}

#[derive(Default)]
struct Fake {
    versions: Vec<Held>,
    /// The token the stand-in accepts; `None` refuses every call until the next login.
    valid: Option<String>,
    logins: usize,
    /// The versions asked to sign, in order.
    signed: Vec<u64>,
    /// Whether reading the key fails.
    keys_down: bool,
    /// How many times the key was asked for.
    reads: usize,
    /// Whether signatures are made with a key the stand-in does not publish.
    forge: bool,
    /// The signing options of the last sign request.
    options: Option<serde_json::Value>,
}

type Shared = Arc<StdMutex<Fake>>;

fn authorised(fake: &Fake, headers: &HeaderMap) -> bool {
    let presented = headers
        .get("X-Vault-Token")
        .and_then(|value| value.to_str().ok());
    fake.valid.is_some() && presented == fake.valid.as_deref()
}

async fn login(
    State(fake): State<Shared>,
    Json(body): Json<serde_json::Value>,
) -> (StatusCode, Json<serde_json::Value>) {
    if body != json!({ "role": ROLE, "jwt": SERVICE_ACCOUNT_TOKEN }) {
        return (StatusCode::FORBIDDEN, Json(json!({})));
    }
    let mut fake = fake.lock().unwrap();
    fake.logins += 1;
    let token = format!("token-{}", fake.logins);
    fake.valid = Some(token.clone());
    (
        StatusCode::OK,
        Json(json!({ "auth": { "client_token": token, "lease_duration": 3600 } })),
    )
}

async fn keys(
    State(fake): State<Shared>,
    headers: HeaderMap,
) -> (StatusCode, Json<serde_json::Value>) {
    let mut fake = fake.lock().unwrap();
    if !authorised(&fake, &headers) {
        return (StatusCode::FORBIDDEN, Json(json!({})));
    }
    fake.reads += 1;
    if fake.keys_down {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
    }
    let keys: serde_json::Map<String, serde_json::Value> = fake
        .versions
        .iter()
        .map(|held| {
            let created = OffsetDateTime::now_utc() - held.age;
            (
                held.number.to_string(),
                json!({
                    "public_key": held.pair.public_pem(),
                    "creation_time": created.format(&Rfc3339).unwrap(),
                }),
            )
        })
        .collect();
    (StatusCode::OK, Json(json!({ "data": { "keys": keys } })))
}

async fn sign(
    State(fake): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> (StatusCode, Json<serde_json::Value>) {
    let mut fake = fake.lock().unwrap();
    if !authorised(&fake, &headers) {
        return (StatusCode::FORBIDDEN, Json(json!({})));
    }
    let number = body
        .get("key_version")
        .and_then(serde_json::Value::as_u64)
        .unwrap();
    let input = STANDARD
        .decode(
            body.get("input")
                .and_then(serde_json::Value::as_str)
                .unwrap(),
        )
        .unwrap();
    let held = fake
        .versions
        .iter()
        .find(|held| held.number == number)
        .unwrap();
    let signature = if fake.forge {
        match held.pair {
            Pair::Rsa(_) => Pair::rsa().sign(&input),
            Pair::Es(_) => Pair::es().sign(&input),
        }
    } else {
        held.pair.sign(&input)
    };
    fake.signed.push(number);
    fake.options = Some(body);
    (
        StatusCode::OK,
        Json(json!({ "data": { "signature": format!("vault:v{number}:{signature}") } })),
    )
}

/// A stand-in OpenBao holding `versions` of the key `codehub-authzen`, and a signer of it.
async fn start(versions: Vec<Held>) -> (Shared, TransitSigner) {
    let fake: Shared = Arc::new(StdMutex::new(Fake {
        versions,
        ..Fake::default()
    }));
    let router = Router::new()
        .route("/v1/auth/kubernetes/login", post(login))
        .route("/v1/transit/keys/codehub-authzen", get(keys))
        .route("/v1/transit/sign/codehub-authzen", post(sign))
        .with_state(Arc::clone(&fake));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let token_file = std::env::temp_dir().join(format!(
        "jwt-signer-{}-{}",
        std::process::id(),
        address.port()
    ));
    std::fs::write(&token_file, format!("{SERVICE_ACCOUNT_TOKEN}\n")).unwrap();
    let transit = Transit::new(
        reqwest::Client::new(),
        TransitSettings {
            address: format!("http://{address}/"),
            mount: "transit".to_owned(),
            auth_path: "kubernetes".to_owned(),
            role: ROLE.to_owned(),
            token_file,
        },
    );
    (fake, TransitSigner::new(transit, "codehub-authzen"))
}

fn held(number: u64, age_secs: u64, pair: Pair) -> Held {
    Held {
        number,
        age: Duration::from_secs(age_secs),
        pair,
    }
}

/// The claims of `token`, verified by jsonwebtoken with the key of `keys` its header names.
fn verified(keys: &JwkSet, token: &str) -> serde_json::Value {
    let kid = jsonwebtoken::decode_header(token).unwrap().kid.unwrap();
    let jwk = keys.keys.iter().find(|jwk| jwk.kid == kid).unwrap();
    let jwk: jsonwebtoken::jwk::Jwk =
        serde_json::from_value(serde_json::to_value(jwk).unwrap()).unwrap();
    let algorithm = jsonwebtoken::decode_header(token).unwrap().alg;
    let mut validation = Validation::new(algorithm);
    validation.required_spec_claims.clear();
    validation.validate_exp = false;
    jsonwebtoken::decode::<serde_json::Value>(
        token,
        &DecodingKey::from_jwk(&jwk).unwrap(),
        &validation,
    )
    .unwrap()
    .claims
}

const OLD: u64 = 40 * 24 * 3600;
const PUBLISHED: u64 = 11 * 60;
const NEW: u64 = 60;

#[tokio::test]
async fn publishes_the_newest_two_versions_named_by_their_thumbprints() {
    let (_, signer) = start(vec![
        held(1, OLD + OLD, Pair::rsa()),
        held(2, OLD, Pair::rsa()),
        held(3, NEW, Pair::rsa()),
    ])
    .await;
    let keys = signer.public_keys().await.unwrap();

    assert_eq!(keys.keys.len(), 2);
    for jwk in &keys.keys {
        let oracle: jsonwebtoken::jwk::Jwk =
            serde_json::from_value(serde_json::to_value(jwk).unwrap()).unwrap();
        assert_eq!(jwk.kid, oracle.thumbprint(ThumbprintHash::SHA256).unwrap());
        assert_eq!((jwk.alg.as_str(), jwk.usage.as_str()), ("RS256", "sig"));
    }
    assert_ne!(
        keys.keys.first().map(|jwk| &jwk.kid),
        keys.keys.get(1).map(|jwk| &jwk.kid)
    );
}

#[tokio::test]
async fn a_new_version_signs_only_once_it_is_published() {
    let claims = json!({ "sub": "s" });

    // A version made a minute ago is published but not yet read by every verifier: the one
    // before it signs.
    let (fake, signer) = start(vec![held(1, OLD, Pair::rsa()), held(2, NEW, Pair::rsa())]).await;
    let token = signer.sign("t", &claims).await.unwrap();
    assert_eq!(fake.lock().unwrap().signed, vec![1]);
    assert_eq!(
        verified(&signer.public_keys().await.unwrap(), &token),
        claims
    );

    // The control: past the delay, the newest signs.
    let (fake, signer) = start(vec![
        held(1, OLD, Pair::rsa()),
        held(2, PUBLISHED, Pair::rsa()),
    ])
    .await;
    let token = signer.sign("t", &claims).await.unwrap();
    assert_eq!(fake.lock().unwrap().signed, vec![2]);
    assert_eq!(
        verified(&signer.public_keys().await.unwrap(), &token),
        claims
    );
}

#[tokio::test]
async fn a_token_signed_before_a_rotation_and_one_after_both_verify_with_the_published_keys() {
    let (fake, mut signer) = start(vec![held(1, OLD, Pair::es())]).await;
    signer.refresh = Duration::ZERO;
    let claims = json!({ "sub": "s" });
    let before = signer.sign("JWT", &claims).await.unwrap();

    // The key is rotated, and the new version is past the publication delay.
    fake.lock()
        .unwrap()
        .versions
        .push(held(2, PUBLISHED, Pair::es()));
    let after = signer.sign("JWT", &claims).await.unwrap();

    assert_eq!(fake.lock().unwrap().signed, vec![1, 2]);
    let keys = signer.public_keys().await.unwrap();
    assert_eq!(keys.keys.len(), 2);
    assert_eq!(verified(&keys, &before), claims);
    assert_eq!(verified(&keys, &after), claims);
    // The control: a third version leaves the first out, and its token with it.
    fake.lock().unwrap().versions.push(held(3, NEW, Pair::es()));
    let keys = signer.public_keys().await.unwrap();
    let kid = jsonwebtoken::decode_header(&before).unwrap().kid.unwrap();
    assert!(keys.keys.iter().all(|jwk| jwk.kid != kid));
    assert_eq!(verified(&keys, &after), claims);
}

#[tokio::test]
async fn a_key_of_one_version_signs_at_once() {
    let (fake, signer) = start(vec![held(1, NEW, Pair::es())]).await;
    let claims = json!({ "sub": "s" });
    let token = signer.sign("t", &claims).await.unwrap();

    assert_eq!(fake.lock().unwrap().signed, vec![1]);
    assert_eq!(
        verified(&signer.public_keys().await.unwrap(), &token),
        claims
    );
}

#[tokio::test]
async fn asks_for_the_signature_scheme_a_jws_needs() {
    let (fake, signer) = start(vec![held(1, OLD, Pair::rsa())]).await;
    signer.sign("t", &json!({})).await.unwrap();
    let options = fake.lock().unwrap().options.take().unwrap();
    assert_eq!(options.get("signature_algorithm"), Some(&json!("pkcs1v15")));
    assert_eq!(options.get("hash_algorithm"), Some(&json!("sha2-256")));

    let (fake, signer) = start(vec![held(1, OLD, Pair::es())]).await;
    signer.sign("t", &json!({})).await.unwrap();
    let options = fake.lock().unwrap().options.take().unwrap();
    assert_eq!(options.get("marshaling_algorithm"), Some(&json!("jws")));
}

#[tokio::test]
async fn a_signature_that_does_not_verify_is_refused() {
    let (fake, signer) = start(vec![held(1, OLD, Pair::es())]).await;

    // The control: the published key's signature is accepted.
    assert!(signer.sign("t", &json!({})).await.is_ok());
    fake.lock().unwrap().forge = true;
    assert!(signer.sign("t", &json!({})).await.is_err());
}

#[tokio::test]
async fn logs_in_again_when_its_token_is_refused() {
    let (fake, signer) = start(vec![held(1, OLD, Pair::es())]).await;
    signer.sign("t", &json!({})).await.unwrap();
    assert_eq!(fake.lock().unwrap().logins, 1);

    // The token is revoked: the next call is refused once, then made with a new login's.
    fake.lock().unwrap().valid = None;
    signer.sign("t", &json!({})).await.unwrap();
    assert_eq!(fake.lock().unwrap().logins, 2);
    assert_eq!(fake.lock().unwrap().signed, vec![1, 1]);
}

#[tokio::test]
async fn keeps_the_last_keys_read_while_openbao_fails() {
    let (fake, mut signer) = start(vec![held(1, OLD, Pair::es())]).await;
    signer.refresh = Duration::ZERO;
    let read = signer.public_keys().await.unwrap();
    fake.lock().unwrap().keys_down = true;

    assert_eq!(signer.public_keys().await.unwrap(), read);
}

#[tokio::test]
async fn asks_openbao_once_while_a_failed_read_is_remembered() {
    let (fake, mut signer) = start(vec![held(1, OLD, Pair::es())]).await;
    signer.failure_memory = Duration::from_secs(1);
    fake.lock().unwrap().keys_down = true;

    for _ in 0..3 {
        assert!(signer.public_keys().await.is_err());
    }
    assert!(signer.sign("at+jwt", &json!({ "sub": "a" })).await.is_err());
    assert_eq!(fake.lock().unwrap().reads, 1);

    // Once the failure is forgotten, OpenBao is asked again, and its answer taken.
    fake.lock().unwrap().keys_down = false;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(signer.public_keys().await.unwrap().keys.len(), 1);
    assert_eq!(fake.lock().unwrap().reads, 2);
}

#[tokio::test]
async fn signs_with_the_keys_it_holds_while_a_failed_read_is_remembered() {
    let (fake, mut signer) = start(vec![held(1, OLD, Pair::es())]).await;
    signer.refresh = Duration::ZERO;
    let published = signer.public_keys().await.unwrap();
    fake.lock().unwrap().keys_down = true;

    for _ in 0..3 {
        signer.sign("at+jwt", &json!({ "sub": "a" })).await.unwrap();
        assert_eq!(signer.public_keys().await.unwrap(), published);
    }
    // The one read that succeeded and the one that failed.
    assert_eq!(fake.lock().unwrap().reads, 2);
}

#[tokio::test]
async fn publishes_nothing_before_a_first_read() {
    let (fake, mut signer) = start(vec![held(1, OLD, Pair::es())]).await;
    signer.failure_memory = Duration::ZERO;
    fake.lock().unwrap().keys_down = true;

    assert!(signer.public_keys().await.is_err());
    // The control: once OpenBao answers, the key is published.
    fake.lock().unwrap().keys_down = false;
    assert_eq!(signer.public_keys().await.unwrap().keys.len(), 1);
}

#[test]
fn the_publication_delay_covers_a_refresh_and_a_cached_set() {
    let key = Key::p256(
        EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING)
            .unwrap()
            .public_key()
            .as_ref(),
        None,
    )
    .unwrap();
    let now = SystemTime::now();
    let version = |number, age| Version {
        number,
        created: now - Duration::from_secs(age),
        key: key.clone(),
    };
    let versions = [version(2, 0), version(1, OLD)];
    let at = |delay: Duration| TransitSigner::signing(&versions, now + delay).map(|v| v.number);

    assert_eq!(at(REFRESH + MAX_AGE - Duration::from_secs(1)), Some(1));
    assert_eq!(at(REFRESH + MAX_AGE), Some(2));
}

/// The stand-in's encryption: the plaintext's bytes reversed behind a version prefix, which
/// decrypts only for the key it was made under.
async fn encrypt(
    State(fake): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> (StatusCode, Json<serde_json::Value>) {
    if !authorised(&fake.lock().unwrap(), &headers) {
        return (StatusCode::FORBIDDEN, Json(json!({})));
    }
    let mut bytes = STANDARD
        .decode(body["plaintext"].as_str().unwrap())
        .unwrap();
    bytes.reverse();
    let ciphertext = format!("vault:v1:{}", STANDARD.encode(bytes));
    (
        StatusCode::OK,
        Json(json!({ "data": { "ciphertext": ciphertext } })),
    )
}

async fn decrypt(
    State(fake): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> (StatusCode, Json<serde_json::Value>) {
    if !authorised(&fake.lock().unwrap(), &headers) {
        return (StatusCode::FORBIDDEN, Json(json!({})));
    }
    let Some(text) = body["ciphertext"]
        .as_str()
        .unwrap()
        .strip_prefix("vault:v1:")
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "errors": ["invalid ciphertext"] })),
        );
    };
    let mut bytes = STANDARD.decode(text).unwrap();
    bytes.reverse();
    let plaintext = STANDARD.encode(bytes);
    (
        StatusCode::OK,
        Json(json!({ "data": { "plaintext": plaintext } })),
    )
}

/// A Transit session with the stand-in serving login, encryption and decryption under the key
/// `codehub-secrets`.
async fn start_encrypting() -> Arc<Transit> {
    let fake: Shared = Arc::new(StdMutex::new(Fake::default()));
    let router = Router::new()
        .route("/v1/auth/kubernetes/login", post(login))
        .route("/v1/transit/encrypt/codehub-secrets", post(encrypt))
        .route("/v1/transit/decrypt/codehub-secrets", post(decrypt))
        .with_state(fake);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let token_file = std::env::temp_dir().join(format!(
        "jwt-signer-encrypt-{}-{}",
        std::process::id(),
        address.port()
    ));
    std::fs::write(&token_file, format!("{SERVICE_ACCOUNT_TOKEN}\n")).unwrap();
    Transit::new(
        reqwest::Client::new(),
        TransitSettings {
            address: format!("http://{address}/"),
            mount: "transit".to_owned(),
            auth_path: "kubernetes".to_owned(),
            role: ROLE.to_owned(),
            token_file,
        },
    )
}

#[tokio::test]
async fn encrypts_and_decrypts_through_transit_naming_neither_text_in_an_error() {
    let transit = start_encrypting().await;

    let ciphertext = transit
        .encrypt("codehub-secrets", b"npm-value")
        .await
        .unwrap();
    assert!(ciphertext.starts_with("vault:v1:"), "{ciphertext}");
    assert!(!ciphertext.contains("npm-value"));
    assert_eq!(
        transit
            .decrypt("codehub-secrets", &ciphertext)
            .await
            .unwrap(),
        b"npm-value"
    );

    let refused = transit
        .decrypt("codehub-secrets", "other:npm-value")
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("400"), "{refused}");
    assert!(!refused.contains("npm-value"), "{refused}");
    // Opening tells the ciphertext OpenBao refuses from the one it opens.
    assert_eq!(
        transit
            .open("codehub-secrets", "other:npm-value")
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        transit
            .open("codehub-secrets", &ciphertext)
            .await
            .unwrap()
            .as_deref(),
        Some(&b"npm-value"[..])
    );
}
