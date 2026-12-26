//! The OIDC adapter against the test identity provider (Dex), and against a stub issuer for the
//! tokens Dex cannot be made to produce. The stub signs with a key the test generates and serves
//! it from a local discovery and key-set endpoint.

use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use adapter_oidc::OidcIdentityVerification;
use app::domain::organisation::credential::Credential;
use app::domain::organisation::delegation::Binding;
use app::domain::organisation::principal::Identity;
use app::port::driven::organisation::identity_verification::{
    IdentityError, IdentityVerification, Verified,
};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use futures_util::future::join_all;
use jsonwebtoken::jwk::{Jwk, JwkSet};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const AUDIENCE: &str = "codehub";
/// The thumbprint of the key a bot's token is bound to; the verifier reads it and proves nothing.
const JKT: &str = "0ZcOCORZNYy-DWpqq30jZyJGHTN0d2HglBV3uiguA4I";
const REFETCH_INTERVAL: Duration = Duration::from_secs(10);

#[cfg(test)]
fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set; run through `make test`"))
}

#[cfg(test)]
fn credential(token: &str) -> Credential {
    Credential::from_str(token).unwrap()
}

#[cfg(test)]
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[cfg(test)]
fn dex() -> OidcIdentityVerification {
    OidcIdentityVerification::new(
        &env("CODEHUB_TEST_OIDC_ISSUER"),
        AUDIENCE,
        REFETCH_INTERVAL,
        Duration::from_secs(10),
    )
    .unwrap()
}

/// An access token for `user` (`alice`, `bob`, `carol`) from Dex's password grant, with the
/// resource server's audience requested.
#[cfg(test)]
async fn dex_token(user: &str) -> String {
    let issuer = env("CODEHUB_TEST_OIDC_ISSUER");
    let password = env(&format!(
        "CODEHUB_TEST_OIDC_PASSWORD_{}",
        user.to_uppercase()
    ));
    let body = format!(
        "grant_type=password&username={user}%40example.test&password={password}\
         &scope=openid%20audience%3Aserver%3Aclient_id%3Acodehub"
    );
    let response = reqwest::Client::new()
        .post(format!("{issuer}/token"))
        .basic_auth(
            env("CODEHUB_TEST_OIDC_TEST_CLIENT_ID"),
            Some(env("CODEHUB_TEST_OIDC_TEST_CLIENT_SECRET")),
        )
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .unwrap();
    assert!(
        response.status().is_success(),
        "Dex refused {user}'s token request"
    );
    let answer: Value = response.json().await.unwrap();
    answer["access_token"].as_str().unwrap().to_owned()
}

/// A signing key and the key id its public half is published under.
#[cfg(test)]
struct TestKey {
    kid: String,
    der: Vec<u8>,
}

#[cfg(test)]
impl TestKey {
    fn generate(kid: &str) -> Self {
        let pkcs8 =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
                .unwrap();
        Self {
            kid: kid.to_owned(),
            der: pkcs8.as_ref().to_vec(),
        }
    }

    fn jwk(&self) -> Jwk {
        let mut jwk =
            Jwk::from_encoding_key(&EncodingKey::from_ec_der(&self.der), Algorithm::ES256).unwrap();
        jwk.common.key_id = Some(self.kid.clone());
        jwk
    }

    fn sign(&self, claims: &Value) -> String {
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some(self.kid.clone());
        encode(&header, claims, &EncodingKey::from_ec_der(&self.der)).unwrap()
    }
}

#[cfg(test)]
fn key_set(keys: &[&TestKey]) -> String {
    let set = JwkSet {
        keys: keys.iter().map(|key| key.jwk()).collect(),
    };
    serde_json::to_string(&set).unwrap()
}

/// A local issuer: serves a discovery document and a replaceable key set, and counts key-set
/// requests.
#[cfg(test)]
struct Stub {
    issuer: String,
    jwks: Arc<Mutex<String>>,
    jwks_requests: Arc<AtomicUsize>,
}

#[cfg(test)]
impl Stub {
    /// Starts the stub serving `jwks`; its discovery document names `claimed_issuer` where given.
    async fn start(jwks: String, claimed_issuer: Option<&str>) -> Self {
        Self::start_answering_after(jwks, claimed_issuer, Duration::ZERO).await
    }

    /// As [`Stub::start`], with each key-set request answered `delay` after it arrives.
    async fn start_answering_after(
        jwks: String,
        claimed_issuer: Option<&str>,
        delay: Duration,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let discovery = json!({
            "issuer": claimed_issuer.unwrap_or(&issuer),
            "jwks_uri": format!("{issuer}/keys"),
        })
        .to_string();
        let jwks = Arc::new(Mutex::new(jwks));
        let jwks_requests = Arc::new(AtomicUsize::new(0));
        let (served_jwks, counter) = (Arc::clone(&jwks), Arc::clone(&jwks_requests));
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0; 4096];
                let read = socket.read(&mut buffer).await.unwrap();
                let request = String::from_utf8_lossy(buffer.get(..read).unwrap()).into_owned();
                let body = match request.split_whitespace().nth(1) {
                    Some("/.well-known/openid-configuration") => discovery.clone(),
                    Some("/keys") => {
                        counter.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(delay).await;
                        served_jwks.lock().unwrap().clone()
                    }
                    _ => String::new(),
                };
                let status = if body.is_empty() {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        Self {
            issuer,
            jwks,
            jwks_requests,
        }
    }

    fn verifier(&self) -> OidcIdentityVerification {
        self.verifier_refetching_after(REFETCH_INTERVAL)
    }

    fn verifier_refetching_after(&self, interval: Duration) -> OidcIdentityVerification {
        OidcIdentityVerification::new(&self.issuer, AUDIENCE, interval, Duration::from_secs(10))
            .unwrap()
    }

    /// Claims of a bot's token this stub issued for `owner` in the shape of ADR 0100: codehub's
    /// audience alone, ten minutes, a scope and a DPoP key, with the bot `grn:acme/iam/bot/b`
    /// acting.
    fn bot_claims(&self, owner: &str) -> Value {
        let issued = now();
        json!({
            "iss": self.issuer,
            "sub": owner,
            "aud": AUDIENCE,
            "iat": issued,
            "exp": issued + 600,
            "scope": "codehub:repo.read codehub:repo.write",
            "cnf": {"jkt": JKT},
            "act": {"sub": "grn:acme/iam/bot/b"},
        })
    }

    /// Claims of a token this stub issued for `subject`, valid for an hour.
    fn claims(&self, subject: &str) -> Value {
        json!({
            "iss": self.issuer,
            "sub": subject,
            "aud": [AUDIENCE, "other"],
            "iat": now(),
            "exp": now() + 3600,
        })
    }

    fn requests(&self) -> usize {
        self.jwks_requests.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn verifies_a_dex_token_to_the_principal_of_its_user() {
    let verifier = dex();
    let alice = verifier
        .verify(&credential(&dex_token("alice").await))
        .await
        .unwrap();
    let bob = verifier
        .verify(&credential(&dex_token("bob").await))
        .await
        .unwrap();
    let alice_again = verifier
        .verify(&credential(&dex_token("alice").await))
        .await
        .unwrap();

    assert_eq!(alice.identity.issuer(), env("CODEHUB_TEST_OIDC_ISSUER"));
    assert_eq!(alice.act, None);
    assert_eq!(alice, alice_again);
    assert_ne!(alice, bob);
}

#[tokio::test]
async fn rejects_a_dex_token_whose_payload_was_swapped_for_another_users() {
    let verifier = dex();
    let alice_token = dex_token("alice").await;
    let bob_token = dex_token("bob").await;
    let mut alice_parts = alice_token.split('.');
    let mut bob_parts = bob_token.split('.');
    let (header, signature) = (alice_parts.next().unwrap(), alice_parts.nth(1).unwrap());
    let payload = bob_parts.nth(1).unwrap();
    let forged = format!("{header}.{payload}.{signature}");

    assert_eq!(
        verifier.verify(&credential(&forged)).await,
        Err(IdentityError::Rejected)
    );
    assert!(verifier.verify(&credential(&alice_token)).await.is_ok());
    assert!(verifier.verify(&credential(&bob_token)).await.is_ok());
}

#[tokio::test]
async fn rejects_a_dex_token_for_another_audience() {
    let token = credential(&dex_token("alice").await);
    let wrong = OidcIdentityVerification::new(
        &env("CODEHUB_TEST_OIDC_ISSUER"),
        "elsewhere",
        REFETCH_INTERVAL,
        Duration::from_secs(10),
    )
    .unwrap();

    assert_eq!(wrong.verify(&token).await, Err(IdentityError::Rejected));
    assert!(dex().verify(&token).await.is_ok());
}

#[tokio::test]
async fn rejects_text_that_is_not_a_token() {
    let verifier = dex();
    let unsigned = "eyJhbGciOiJub25lIiwidHlwIjoiSldUIiwia2lkIjoiazEifQ.e30.";

    for garbage in ["not-a-token", "a.b.c", "..", unsigned] {
        assert_eq!(
            verifier.verify(&credential(garbage)).await,
            Err(IdentityError::Rejected),
            "{garbage}"
        );
    }
}

#[tokio::test]
async fn reports_an_unreachable_issuer_as_a_backend_failure() {
    let token = credential(&dex_token("alice").await);
    let unreachable = OidcIdentityVerification::new(
        "http://127.0.0.1:1",
        AUDIENCE,
        REFETCH_INTERVAL,
        Duration::from_secs(10),
    )
    .unwrap();

    assert!(matches!(
        unreachable.verify(&token).await,
        Err(IdentityError::Backend(_))
    ));
}

#[tokio::test]
async fn verifies_a_stub_token_and_rejects_the_same_token_when_one_claim_is_wrong() {
    let key = TestKey::generate("k1");
    let stub = Stub::start(key_set(&[&key]), None).await;
    let verifier = stub.verifier();
    let good = stub.claims("ada");
    let cases = [
        ("expired", json!({"exp": now() - 86_400})),
        ("wrong issuer", json!({"iss": "https://elsewhere.test"})),
        ("wrong audience", json!({"aud": ["elsewhere"]})),
        ("not yet valid", json!({"nbf": now() + 86_400})),
    ];

    let principal = verifier
        .verify(&credential(&key.sign(&good)))
        .await
        .unwrap();
    assert_eq!(
        principal,
        Verified::identity(Identity::new(&stub.issuer, "ada").unwrap())
    );
    for (name, change) in cases {
        let mut claims = good.clone();
        claims
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        assert_eq!(
            verifier.verify(&credential(&key.sign(&claims))).await,
            Err(IdentityError::Rejected),
            "{name}"
        );
    }
}

#[tokio::test]
async fn verifies_a_bot_token_to_its_owner_with_its_actor_scope_and_key() {
    let key = TestKey::generate("k1");
    let stub = Stub::start(key_set(&[&key]), None).await;
    let claims = stub.bot_claims("owner");

    let verified = stub
        .verifier()
        .verify(&credential(&key.sign(&claims)))
        .await
        .unwrap();

    assert_eq!(
        verified.identity,
        Identity::new(&stub.issuer, "owner").unwrap()
    );
    assert_eq!(verified.binding, Some(Binding::Key(JKT.to_owned())));
    // `act` names no issuer, so the actor's is the token's.
    let act = verified.act.unwrap();
    assert_eq!(act.actor().issuer(), stub.issuer);
    assert_eq!(act.actor().subject(), "grn:acme/iam/bot/b");
    let delegation = act.delegation().unwrap();
    assert!(delegation.scope().names("codehub:repo.read"));
    assert!(delegation.scope().names("codehub:repo.write"));
    assert!(!delegation.scope().names("codehub:repo.release"));
    assert_eq!(Some(delegation.expires_at()), claims["exp"].as_u64());
}

#[tokio::test]
async fn refuses_a_bot_token_breaking_each_rule_of_adr_0102_and_verifies_it_keeping_them() {
    let key = TestKey::generate("k1");
    let stub = Stub::start(key_set(&[&key]), None).await;
    let verifier = stub.verifier();
    let good = stub.bot_claims("owner");
    let issued = good["iat"].as_u64().unwrap();
    // The control: the token keeping every rule verifies.
    assert!(verifier.verify(&credential(&key.sign(&good))).await.is_ok());

    for (name, change) in [
        (
            "an audience beside codehub's",
            json!({"aud": [AUDIENCE, "other"]}),
        ),
        ("codehub's audience in an array", json!({"aud": [AUDIENCE]})),
        ("601 seconds", json!({"exp": issued + 601})),
        ("no iat", json!({"iat": null})),
        (
            "issued ten minutes ahead",
            json!({"iat": issued + 600, "exp": issued + 1200}),
        ),
        ("no scope", json!({"scope": null})),
        ("no cnf", json!({"cnf": null})),
        ("a cnf naming no key", json!({"cnf": {}})),
        (
            "a cnf naming a key and a certificate",
            json!({"cnf": {"jkt": JKT, "x5t#S256": JKT}}),
        ),
        ("a cnf whose jkt is no string", json!({"cnf": {"jkt": 7}})),
    ] {
        let mut claims = good.clone();
        for (claim, value) in change.as_object().unwrap() {
            if value.is_null() {
                claims.as_object_mut().unwrap().remove(claim);
            } else {
                claims[claim] = value.clone();
            }
        }
        assert_eq!(
            verifier.verify(&credential(&key.sign(&claims))).await,
            Err(IdentityError::Rejected),
            "{name}"
        );
    }
}

#[tokio::test]
async fn refuses_the_old_service_token_with_act_and_no_scope_or_cnf_for_an_hour() {
    const BOT: &str = "grn:acme/iam/bot/declaration-1";
    let key = TestKey::generate("k1");
    let stub = Stub::start(key_set(&[&key]), None).await;
    let verifier = stub.verifier();
    // The shape of a garam bot's workspace token (garam-bot ADR 0054): one audience, `act`, no
    // `scope` or `cnf`, one hour.
    let issued = now();
    let service = json!({
        "iss": stub.issuer,
        "sub": BOT,
        "aud": AUDIENCE,
        "act": {"sub": "grn:acme/iam/project/site"},
        "iat": issued,
        "exp": issued + 3600,
    });
    let mut without_act = service.clone();
    without_act.as_object_mut().unwrap().remove("act");

    assert_eq!(
        verifier.verify(&credential(&key.sign(&service))).await,
        Err(IdentityError::Rejected)
    );
    // The control: the same token without `act` is a bearer token, checked as before.
    assert_eq!(
        verifier
            .verify(&credential(&key.sign(&without_act)))
            .await
            .unwrap(),
        Verified::identity(Identity::new(&stub.issuer, BOT).unwrap())
    );
}

#[tokio::test]
async fn refuses_a_token_naming_a_bots_run_without_act_and_verifies_it_naming_none() {
    let key = TestKey::generate("k1");
    let stub = Stub::start(key_set(&[&key]), None).await;
    let verifier = stub.verifier();
    let own = stub.claims("ada");
    let mut run = own.clone();
    run["bot_run"] = json!("run-7");
    let mut null_run = own.clone();
    null_run["bot_run"] = Value::Null;

    assert_eq!(
        verifier.verify(&credential(&key.sign(&run))).await,
        Err(IdentityError::Rejected)
    );
    assert_eq!(
        verifier.verify(&credential(&key.sign(&null_run))).await,
        Err(IdentityError::Rejected)
    );
    // The control: the same token naming no run is the principal's own call.
    assert_eq!(
        verifier.verify(&credential(&key.sign(&own))).await.unwrap(),
        Verified::identity(Identity::new(&stub.issuer, "ada").unwrap())
    );
}

#[tokio::test]
async fn reads_the_key_a_token_without_act_is_bound_to_and_refuses_a_cnf_naming_none() {
    let key = TestKey::generate("k1");
    let stub = Stub::start(key_set(&[&key]), None).await;
    let verifier = stub.verifier();
    let mut bound = stub.claims("ada");
    bound["cnf"] = json!({"x5t#S256": "certificate-thumbprint"});
    let mut unprovable = stub.claims("ada");
    unprovable["cnf"] = json!({"jwk": {"kty": "EC"}});

    assert_eq!(
        verifier
            .verify(&credential(&key.sign(&bound)))
            .await
            .unwrap()
            .binding,
        Some(Binding::Certificate("certificate-thumbprint".to_owned()))
    );
    assert_eq!(
        verifier.verify(&credential(&key.sign(&unprovable))).await,
        Err(IdentityError::Rejected)
    );
}

#[tokio::test]
async fn keeps_a_bot_tokens_outermost_act_chain_device_and_run() {
    let key = TestKey::generate("k1");
    let stub = Stub::start(key_set(&[&key]), None).await;
    // The shape of ADR 0100: the owner in `sub`, the bot in `act`, an earlier bot nested, the
    // device in `client_id`.
    let mut claims = stub.bot_claims("owner");
    claims["client_id"] = json!("grn:acme/iam/device/d1");
    claims["bot_run"] = json!("run-7");
    claims["act"] = json!({
        "iss": stub.issuer,
        "sub": "grn:acme/iam/bot/b2",
        "act": {"iss": "https://earlier.test", "sub": "grn:acme/iam/bot/b1"},
    });

    let verified = stub
        .verifier()
        .verify(&credential(&key.sign(&claims)))
        .await
        .unwrap();

    assert_eq!(
        verified.identity,
        Identity::new(&stub.issuer, "owner").unwrap()
    );
    let act = verified.act.unwrap();
    assert_eq!(act.actor().subject(), "grn:acme/iam/bot/b2");
    assert_eq!(act.chain().len(), 1);
    assert_eq!(act.chain()[0].issuer(), "https://earlier.test");
    assert_eq!(act.chain()[0].subject(), "grn:acme/iam/bot/b1");
    assert_eq!(act.device(), Some("grn:acme/iam/device/d1"));
    assert_eq!(act.run(), Some("run-7"));
}

#[tokio::test]
async fn rejects_a_token_whose_act_is_malformed_and_accepts_it_without_act() {
    let key = TestKey::generate("k1");
    let stub = Stub::start(key_set(&[&key]), None).await;
    let verifier = stub.verifier();
    let mut good = stub.bot_claims("owner");
    // A client id that is no string is not recorded, and refuses nothing, as before.
    good["client_id"] = json!(7);
    // The controls: the claims verify with a well-formed `act`, to its actor, and without one, to
    // no actor.
    assert!(
        verifier
            .verify(&credential(&key.sign(&good)))
            .await
            .unwrap()
            .act
            .is_some()
    );
    let mut without_act = good.clone();
    without_act.as_object_mut().unwrap().remove("act");
    assert_eq!(
        verifier
            .verify(&credential(&key.sign(&without_act)))
            .await
            .unwrap()
            .act,
        None
    );
    for (name, act) in [
        ("not an object", json!("grn:acme/iam/bot/b")),
        ("null", Value::Null),
        ("an array", json!([{"sub": "b"}])),
        ("no sub", json!({"iss": stub.issuer})),
        ("sub not a string", json!({"sub": 7})),
        ("empty sub", json!({"sub": ""})),
        ("iss not a string", json!({"sub": "b", "iss": 7})),
        ("iss null", json!({"sub": "b", "iss": null})),
        ("iss with whitespace", json!({"sub": "b", "iss": "a b"})),
        ("sub with a line break", json!({"sub": "b\nforged"})),
        (
            "nested sub with a control character",
            json!({"sub": "b", "act": {"sub": "a\u{0}"}}),
        ),
        ("nested null", json!({"sub": "b", "act": null})),
        (
            "nested without sub",
            json!({"sub": "b", "act": {"iss": stub.issuer}}),
        ),
    ] {
        let mut claims = good.clone();
        claims["act"] = act;
        assert_eq!(
            verifier.verify(&credential(&key.sign(&claims))).await,
            Err(IdentityError::Rejected),
            "{name}"
        );
    }
}

#[tokio::test]
async fn rejects_a_stub_token_missing_a_required_claim() {
    let key = TestKey::generate("k1");
    let stub = Stub::start(key_set(&[&key]), None).await;
    let verifier = stub.verifier();
    let good = stub.claims("ada");

    assert!(verifier.verify(&credential(&key.sign(&good))).await.is_ok());
    for claim in ["exp", "iss", "aud", "sub"] {
        let mut claims = good.clone();
        claims.as_object_mut().unwrap().remove(claim);
        assert_eq!(
            verifier.verify(&credential(&key.sign(&claims))).await,
            Err(IdentityError::Rejected),
            "without {claim}"
        );
    }
}

#[tokio::test]
async fn rejects_a_token_signed_by_a_key_the_issuer_did_not_publish() {
    let published = TestKey::generate("k1");
    let stranger = TestKey::generate("k1");
    let stub = Stub::start(key_set(&[&published]), None).await;
    let verifier = stub.verifier();
    let claims = stub.claims("ada");

    assert!(
        verifier
            .verify(&credential(&published.sign(&claims)))
            .await
            .is_ok()
    );
    assert_eq!(
        verifier.verify(&credential(&stranger.sign(&claims))).await,
        Err(IdentityError::Rejected)
    );
}

#[tokio::test]
async fn rejects_an_hmac_token_naming_a_published_hmac_key() {
    let key = TestKey::generate("k1");
    let secret = [0_u8; 24];
    let jwks = json!({"keys": [
        serde_json::to_value(key.jwk()).unwrap(),
        {"kty": "oct", "kid": "hmac", "k": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"},
    ]})
    .to_string();
    let stub = Stub::start(jwks, None).await;
    let verifier = stub.verifier();
    let claims = stub.claims("ada");
    let mut header = Header::new(Algorithm::HS256);
    header.kid = Some("hmac".to_owned());
    let forged = encode(
        &header,
        &claims,
        &EncodingKey::from_secret(&secret).unwrap(),
    )
    .unwrap();

    assert!(
        verifier
            .verify(&credential(&key.sign(&claims)))
            .await
            .is_ok()
    );
    assert_eq!(
        verifier.verify(&credential(&forged)).await,
        Err(IdentityError::Rejected)
    );
}

#[tokio::test]
async fn rejects_a_token_that_names_no_key_id() {
    let key = TestKey::generate("k1");
    let stub = Stub::start(key_set(&[&key]), None).await;
    let verifier = stub.verifier();
    let claims = stub.claims("ada");
    let anonymous = encode(
        &Header::new(Algorithm::ES256),
        &claims,
        &EncodingKey::from_ec_der(&key.der),
    )
    .unwrap();

    assert_eq!(
        verifier.verify(&credential(&anonymous)).await,
        Err(IdentityError::Rejected)
    );
    assert_eq!(
        stub.requests(),
        0,
        "a token naming no key must not cause a fetch"
    );
    assert!(
        verifier
            .verify(&credential(&key.sign(&claims)))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn caches_the_key_set_between_verifications() {
    let key = TestKey::generate("k1");
    let stub = Stub::start(key_set(&[&key]), None).await;
    let verifier = stub.verifier();
    let token = credential(&key.sign(&stub.claims("ada")));

    verifier.verify(&token).await.unwrap();
    verifier.verify(&token).await.unwrap();

    assert_eq!(stub.requests(), 1);
}

#[tokio::test]
async fn fetches_the_key_set_again_when_a_token_names_an_unknown_key_id() {
    let old = TestKey::generate("old");
    let new = TestKey::generate("new");
    let stub = Stub::start(key_set(&[&old]), None).await;
    let verifier = stub.verifier_refetching_after(Duration::ZERO);
    let claims = stub.claims("ada");
    verifier
        .verify(&credential(&old.sign(&claims)))
        .await
        .unwrap();
    assert_eq!(
        verifier.verify(&credential(&new.sign(&claims))).await,
        Err(IdentityError::Rejected)
    );

    *stub.jwks.lock().unwrap() = key_set(&[&old, &new]);
    let requests_before = stub.requests();

    assert!(
        verifier
            .verify(&credential(&new.sign(&claims)))
            .await
            .is_ok()
    );
    assert_eq!(stub.requests(), requests_before + 1);
    assert!(
        verifier
            .verify(&credential(&old.sign(&claims)))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn fetches_the_key_set_once_per_interval_however_many_unknown_key_ids_arrive() {
    let key = TestKey::generate("k1");
    let one = TestKey::generate("unknown-1");
    let two = TestKey::generate("unknown-2");
    let stub = Stub::start(key_set(&[&key]), None).await;
    let verifier = stub.verifier();
    let claims = stub.claims("ada");
    verifier
        .verify(&credential(&key.sign(&claims)))
        .await
        .unwrap();
    assert_eq!(stub.requests(), 1);

    for stranger in [&one, &two, &one] {
        assert_eq!(
            verifier.verify(&credential(&stranger.sign(&claims))).await,
            Err(IdentityError::Rejected)
        );
    }

    assert_eq!(stub.requests(), 1);
}

#[tokio::test]
async fn reports_a_discovery_document_for_another_issuer_as_a_backend_failure() {
    let key = TestKey::generate("k1");
    let honest = Stub::start(key_set(&[&key]), None).await;
    let lying = Stub::start(key_set(&[&key]), Some("https://elsewhere.test")).await;
    let token = credential(&key.sign(&honest.claims("ada")));
    let lying_token = credential(&key.sign(&lying.claims("ada")));

    assert!(honest.verifier().verify(&token).await.is_ok());
    assert!(matches!(
        lying.verifier().verify(&lying_token).await,
        Err(IdentityError::Backend(_))
    ));
}

#[tokio::test]
async fn verifies_every_token_that_arrives_during_the_first_key_set_fetch() {
    let key = TestKey::generate("k1");
    let stub =
        Stub::start_answering_after(key_set(&[&key]), None, Duration::from_millis(300)).await;
    let verifier = stub.verifier();
    let token = credential(&key.sign(&stub.claims("ada")));

    let results = join_all((0..8).map(|_| verifier.verify(&token))).await;

    for result in results {
        assert_eq!(
            result,
            Ok(Verified::identity(
                Identity::new(&stub.issuer, "ada").unwrap()
            ))
        );
    }
    assert_eq!(stub.requests(), 1);
}

#[tokio::test]
async fn rejects_an_unknown_key_id_that_arrives_during_a_fetch_without_fetching_again() {
    let key = TestKey::generate("k1");
    let stranger = TestKey::generate("unknown");
    let stub =
        Stub::start_answering_after(key_set(&[&key]), None, Duration::from_millis(300)).await;
    let verifier = stub.verifier();
    let claims = stub.claims("ada");
    let known = credential(&key.sign(&claims));
    let unknown = credential(&stranger.sign(&claims));

    let (waited, refused) = tokio::join!(verifier.verify(&known), verifier.verify(&unknown));

    assert!(waited.is_ok());
    assert_eq!(refused, Err(IdentityError::Rejected));
    assert_eq!(stub.requests(), 1);
}

#[tokio::test]
async fn holds_the_refetch_interval_after_a_failed_fetch() {
    let key = TestKey::generate("k1");
    let stub = Stub::start(String::new(), None).await;
    let token = credential(&key.sign(&stub.claims("ada")));
    let throttled = stub.verifier();
    let unthrottled = stub.verifier_refetching_after(Duration::ZERO);

    assert!(matches!(
        throttled.verify(&token).await,
        Err(IdentityError::Backend(_))
    ));
    assert_eq!(throttled.verify(&token).await, Err(IdentityError::Rejected));
    assert_eq!(stub.requests(), 1);

    assert!(matches!(
        unthrottled.verify(&token).await,
        Err(IdentityError::Backend(_))
    ));
    assert!(matches!(
        unthrottled.verify(&token).await,
        Err(IdentityError::Backend(_))
    ));
    assert_eq!(stub.requests(), 3);
}
