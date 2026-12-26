//! A bot's token bound to a key reaches a route only under the `DPoP` scheme with a proof of that
//! key made for the request, used once (RFC 9449, ADR 0102).

#[cfg(test)]
pub mod common;

use std::time::{SystemTime, UNIX_EPOCH};

use app::domain::organisation::actor::{Act, ActEntry};
use app::domain::organisation::delegation::{Binding, Delegation, Scope};
use app::port::driven::organisation::identity_verification::Verified;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::Api;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use test_support::contract::NPM_URL;
use tower::ServiceExt;

const TOKEN: &str = "token-ada-bot-bound";

/// The P-256 key a bot's gateway holds and signs its proofs with.
#[cfg(test)]
struct Key(EcdsaKeyPair);

#[cfg(test)]
impl Key {
    fn generate() -> Self {
        let document =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
                .unwrap();
        Self(EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, document.as_ref()).unwrap())
    }

    fn jwk(&self) -> Value {
        let point = self.0.public_key().as_ref();
        json!({
            "kty": "EC",
            "crv": "P-256",
            "x": URL_SAFE_NO_PAD.encode(&point[1..33]),
            "y": URL_SAFE_NO_PAD.encode(&point[33..65]),
        })
    }

    /// The key's RFC 7638 thumbprint, as the token's `cnf.jkt` names it.
    fn thumbprint(&self) -> String {
        let jwk = self.jwk();
        let canonical = format!(
            r#"{{"crv":"P-256","kty":"EC","x":"{}","y":"{}"}}"#,
            jwk["x"].as_str().unwrap(),
            jwk["y"].as_str().unwrap()
        );
        URL_SAFE_NO_PAD.encode(Sha256::digest(canonical.as_bytes()))
    }

    /// A proof for `method` and `path` on the server's public URL, over [`TOKEN`], with the
    /// `jti` `id`, issued now.
    fn proof(&self, method: &str, path: &str, id: &str) -> String {
        let header = json!({"typ": "dpop+jwt", "alg": "ES256", "jwk": self.jwk()});
        let issued = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let claims = json!({
            "jti": id,
            "htm": method,
            "htu": format!("{NPM_URL}{path}"),
            "iat": issued,
            "ath": URL_SAFE_NO_PAD.encode(Sha256::digest(TOKEN.as_bytes())),
        });
        let input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let signature = self.0.sign(&SystemRandom::new(), input.as_bytes()).unwrap();
        format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref()))
    }
}

/// The fixture, with [`TOKEN`] verified as the bot `grn:acme/iam/bot/b` acting for `ada`, bound
/// to `key`.
#[cfg(test)]
fn api(key: &Key) -> Api {
    let api = Api::new();
    let act = Act::from_entries(
        "https://id.test",
        [ActEntry {
            issuer: None,
            subject: "grn:acme/iam/bot/b",
        }],
        None,
        None,
    )
    .unwrap()
    .unwrap()
    .delegated(Delegation::new(Scope::parse("codehub:repo.read"), u64::MAX));
    api.stores.identity.register_verified(
        &TOKEN.parse().unwrap(),
        Verified {
            identity: Api::identity("ada"),
            act: Some(act),
            binding: Some(Binding::Key(key.thumbprint())),
        },
    );
    api
}

/// Sends `GET /v1/principal` with [`TOKEN`] under `scheme` and each of `proofs` as a `DPoP`
/// header, and answers the status and the body.
#[cfg(test)]
async fn whoami(api: &Api, scheme: &str, proofs: &[&str]) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(Method::GET)
        .uri("/v1/principal")
        .header(header::AUTHORIZATION, format!("{scheme} {TOKEN}"));
    for proof in proofs {
        request = request.header("DPoP", *proof);
    }
    let response = api
        .router()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn a_bound_token_with_a_proof_for_the_request_is_the_owners_bot() {
    let key = Key::generate();
    let api = api(&key);

    let (status, body) = whoami(&api, "DPoP", &[&key.proof("GET", "/v1/principal", "p1")]).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["subject"], "ada");
    assert_eq!(body["actor"]["subject"], "grn:acme/iam/bot/b");
}

#[tokio::test]
async fn refuses_a_replayed_proof_and_accepts_a_new_one() {
    let key = Key::generate();
    let api = api(&key);
    let proof = key.proof("GET", "/v1/principal", "p1");

    assert_eq!(whoami(&api, "DPoP", &[&proof]).await.0, StatusCode::OK);
    assert_eq!(
        whoami(&api, "DPoP", &[&proof]).await.0,
        StatusCode::UNAUTHORIZED
    );
    let fresh = key.proof("GET", "/v1/principal", "p2");
    assert_eq!(whoami(&api, "DPoP", &[&fresh]).await.0, StatusCode::OK);
}

#[tokio::test]
async fn refuses_a_proof_made_for_another_url_or_method() {
    let key = Key::generate();
    let api = api(&key);

    let elsewhere = key.proof("GET", "/v1/orgs", "p1");
    assert_eq!(
        whoami(&api, "DPoP", &[&elsewhere]).await.0,
        StatusCode::UNAUTHORIZED
    );
    let other_method = key.proof("POST", "/v1/principal", "p2");
    assert_eq!(
        whoami(&api, "DPoP", &[&other_method]).await.0,
        StatusCode::UNAUTHORIZED
    );
    // The control: a proof for this request is accepted.
    let own = key.proof("GET", "/v1/principal", "p3");
    assert_eq!(whoami(&api, "DPoP", &[&own]).await.0, StatusCode::OK);
}

#[tokio::test]
async fn refuses_a_bound_token_as_a_bearer_token_without_a_proof_or_by_another_key() {
    let key = Key::generate();
    let api = api(&key);
    let other = Key::generate();

    assert_eq!(
        whoami(&api, "Bearer", &[]).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(whoami(&api, "DPoP", &[]).await.0, StatusCode::UNAUTHORIZED);
    let by_other = other.proof("GET", "/v1/principal", "p1");
    assert_eq!(
        whoami(&api, "DPoP", &[&by_other]).await.0,
        StatusCode::UNAUTHORIZED
    );
    let two = [
        key.proof("GET", "/v1/principal", "p2"),
        key.proof("GET", "/v1/principal", "p3"),
    ];
    assert_eq!(
        whoami(&api, "DPoP", &[&two[0], &two[1]]).await.0,
        StatusCode::UNAUTHORIZED
    );
    // The control: one proof by its key is accepted.
    let own = key.proof("GET", "/v1/principal", "p4");
    assert_eq!(whoami(&api, "DPoP", &[&own]).await.0, StatusCode::OK);
}
