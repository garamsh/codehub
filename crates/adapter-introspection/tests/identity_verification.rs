//! The introspection adapter against the test identity provider (Keycloak), and against a stub
//! endpoint for the responses Keycloak cannot be made to produce.

use std::str::FromStr;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use adapter_introspection::IntrospectionIdentityVerification;
use app::domain::organisation::credential::Credential;
use app::domain::organisation::delegation::Binding;
use app::port::driven::organisation::identity_verification::{IdentityError, IdentityVerification};
use serde_json::{Value, json};
use test_support::{env, keycloak_token, token_endpoint, wait_for_token_endpoint};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The subject of alice's tokens, which `dev/keycloak/codehub-realm.json` fixes.
const ALICE: &str = "00000000-0000-4000-8000-00000000a11c";

#[cfg(test)]
fn credential(token: &str) -> Credential {
    Credential::from_str(token).unwrap()
}

/// The endpoints of the test identity provider, from its discovery document.
#[cfg(test)]
struct Provider {
    issuer: String,
    introspection: String,
    revocation: String,
}

#[cfg(test)]
impl Provider {
    async fn discover() -> Self {
        wait_for_token_endpoint().await;
        let issuer = env("CODEHUB_TEST_KEYCLOAK_ISSUER");
        let document: Value = reqwest::get(format!("{issuer}/.well-known/openid-configuration"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let endpoint = |name: &str| document[name].as_str().unwrap().to_owned();
        Self {
            introspection: endpoint("introspection_endpoint"),
            revocation: endpoint("revocation_endpoint"),
            issuer,
        }
    }

    fn verifier(&self) -> IntrospectionIdentityVerification {
        self.verifier_with_secret(&env("CODEHUB_TEST_KEYCLOAK_INTROSPECTION_CLIENT_SECRET"))
    }

    fn verifier_with_secret(&self, secret: &str) -> IntrospectionIdentityVerification {
        IntrospectionIdentityVerification::new(
            &self.introspection,
            &env("CODEHUB_TEST_KEYCLOAK_INTROSPECTION_CLIENT_ID"),
            secret,
            &self.issuer,
            &env("CODEHUB_TEST_KEYCLOAK_AUDIENCE"),
            Duration::from_secs(10),
        )
        .unwrap()
    }

    /// What the introspection endpoint answers the adapter's client for `token`.
    async fn introspect(&self, token: &str) -> Value {
        reqwest::Client::new()
            .post(&self.introspection)
            .basic_auth(
                env("CODEHUB_TEST_KEYCLOAK_INTROSPECTION_CLIENT_ID"),
                Some(env("CODEHUB_TEST_KEYCLOAK_INTROSPECTION_CLIENT_SECRET")),
            )
            .form(&[("token", token)])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn verifies_a_token_for_codehubs_audience_to_the_principal_of_its_user() {
    let provider = Provider::discover().await;
    let verifier = provider.verifier();

    let alice = verifier
        .verify(&credential(&keycloak_token("TEST", "alice").await))
        .await
        .unwrap();
    let bob = verifier
        .verify(&credential(&keycloak_token("TEST", "bob").await))
        .await
        .unwrap();

    assert_eq!(alice.identity.issuer(), provider.issuer);
    assert_eq!(alice.identity.subject(), ALICE);
    assert_eq!(alice.act, None);
    assert_ne!(alice, bob);
}

#[tokio::test]
async fn rejects_a_token_for_another_audience() {
    let provider = Provider::discover().await;
    let verifier = provider.verifier();
    let accepted = keycloak_token("TEST", "alice").await;
    let other = keycloak_token("OTHER", "alice").await;

    // The control: the provider calls the other token active, so the audience is what refuses it.
    let introspected = provider.introspect(&other).await;
    assert_eq!(introspected["active"], json!(true));
    assert!(
        !introspected["aud"]
            .as_array()
            .unwrap()
            .contains(&json!(env("CODEHUB_TEST_KEYCLOAK_AUDIENCE")))
    );
    assert!(verifier.verify(&credential(&accepted)).await.is_ok());
    assert_eq!(
        verifier.verify(&credential(&other)).await,
        Err(IdentityError::Rejected)
    );
}

/// How long a token of the `SHORT` client lives, which `dev/keycloak/codehub-realm.json` fixes.
#[cfg(test)]
const SHORT_LIFETIME: Duration = Duration::from_secs(2);

/// A token of the `SHORT` client that `verifier` accepted. A token the verifier refuses is a
/// failure when it was refused inside its lifetime; when the request and the check took longer
/// than the lifetime, the token may have expired before it was checked, which says nothing about
/// the verifier, so a fresh one is asked for.
#[cfg(test)]
async fn short_lived_token_the_verifier_accepts(
    verifier: &IntrospectionIdentityVerification,
) -> String {
    for _ in 0..5 {
        let started = Instant::now();
        let token = keycloak_token("SHORT", "alice").await;
        if verifier.verify(&credential(&token)).await.is_ok() {
            return token;
        }
        assert!(
            started.elapsed() >= SHORT_LIFETIME,
            "the verifier refused a token inside its lifetime"
        );
    }
    panic!("no token of the SHORT client was checked inside its lifetime");
}

#[tokio::test]
async fn rejects_an_expired_token() {
    let provider = Provider::discover().await;
    let verifier = provider.verifier();
    let token = short_lived_token_the_verifier_accepts(&verifier).await;

    tokio::time::sleep(Duration::from_secs(3)).await;

    assert_eq!(
        verifier.verify(&credential(&token)).await,
        Err(IdentityError::Rejected)
    );
}

#[tokio::test]
async fn rejects_a_revoked_token() {
    let provider = Provider::discover().await;
    let verifier = provider.verifier();
    let token = keycloak_token("TEST", "alice").await;
    assert!(verifier.verify(&credential(&token)).await.is_ok());

    let revoked = reqwest::Client::new()
        .post(&provider.revocation)
        .basic_auth(
            env("CODEHUB_TEST_KEYCLOAK_TEST_CLIENT_ID"),
            Some(env("CODEHUB_TEST_KEYCLOAK_TEST_CLIENT_SECRET")),
        )
        .form(&[("token", token.as_str())])
        .send()
        .await
        .unwrap();
    assert!(revoked.status().is_success());

    assert_eq!(
        verifier.verify(&credential(&token)).await,
        Err(IdentityError::Rejected)
    );
}

#[tokio::test]
async fn discovers_the_configured_issuer_and_the_endpoints_the_adapter_uses() {
    let issuer = env("CODEHUB_TEST_KEYCLOAK_ISSUER");
    let document: Value = reqwest::get(format!("{issuer}/.well-known/openid-configuration"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(document["issuer"], json!(issuer));
    for endpoint in [
        "token_endpoint",
        "introspection_endpoint",
        "revocation_endpoint",
    ] {
        assert!(
            document[endpoint]
                .as_str()
                .is_some_and(|url| url.starts_with(&issuer)),
            "{endpoint} is not under the issuer: {document}"
        );
    }
}

#[tokio::test]
async fn verifies_a_token_exchanged_by_rfc_8693_for_codehubs_audience() {
    let provider = Provider::discover().await;
    let verifier = provider.verifier();
    let upstream = keycloak_token("UPSTREAM", "alice").await;
    // The control: the upstream token is not for codehub's audience.
    assert_eq!(
        verifier.verify(&credential(&upstream)).await,
        Err(IdentityError::Rejected)
    );

    let answer: Value = reqwest::Client::new()
        .post(token_endpoint())
        .basic_auth(
            env("CODEHUB_TEST_KEYCLOAK_EXCHANGE_CLIENT_ID"),
            Some(env("CODEHUB_TEST_KEYCLOAK_EXCHANGE_CLIENT_SECRET")),
        )
        .form(&[
            (
                "grant_type",
                "urn:ietf:params:oauth:grant-type:token-exchange",
            ),
            ("subject_token", upstream.as_str()),
            (
                "subject_token_type",
                "urn:ietf:params:oauth:token-type:access_token",
            ),
            (
                "requested_token_type",
                "urn:ietf:params:oauth:token-type:access_token",
            ),
            ("audience", &env("CODEHUB_TEST_KEYCLOAK_AUDIENCE")),
            (
                "audience",
                &env("CODEHUB_TEST_KEYCLOAK_INTROSPECTION_CLIENT_ID"),
            ),
        ])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let exchanged = answer["access_token"]
        .as_str()
        .unwrap_or_else(|| panic!("Keycloak exchanged no token: {answer}"));

    let principal = verifier.verify(&credential(exchanged)).await.unwrap();
    assert_eq!(principal.identity.issuer(), provider.issuer);
    assert_eq!(principal.identity.subject(), ALICE);
}

#[tokio::test]
async fn rejects_a_token_the_provider_does_not_know() {
    let provider = Provider::discover().await;

    assert_eq!(
        provider.verifier().verify(&credential("not-a-token")).await,
        Err(IdentityError::Rejected)
    );
}

#[tokio::test]
async fn fails_where_the_provider_refuses_the_clients_credentials() {
    let provider = Provider::discover().await;
    let token = keycloak_token("TEST", "alice").await;

    let refused = provider
        .verifier_with_secret("wrong-secret")
        .verify(&credential(&token))
        .await;

    assert!(
        matches!(refused, Err(IdentityError::Backend(_))),
        "{refused:?}"
    );
    assert!(
        provider
            .verifier()
            .verify(&credential(&token))
            .await
            .is_ok()
    );
}

/// A local endpoint that answers every request with one status and body, and keeps the requests.
#[cfg(test)]
struct Stub {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

#[cfg(test)]
impl Stub {
    async fn start(status: &str, body: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/introspect", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (kept, status, body) = (Arc::clone(&requests), status.to_owned(), body.to_owned());
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0; 4096];
                let read = socket.read(&mut buffer).await.unwrap();
                let request = String::from_utf8_lossy(buffer.get(..read).unwrap()).into_owned();
                kept.lock().unwrap().push(request);
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        Self { url, requests }
    }

    async fn answering(body: Value) -> Self {
        Self::start("200 OK", &body.to_string()).await
    }

    fn verifier(&self) -> IntrospectionIdentityVerification {
        IntrospectionIdentityVerification::new(
            &self.url,
            "resource-client",
            "resource-secret",
            "https://configured.example",
            "codehub",
            Duration::from_secs(10),
        )
        .unwrap()
    }
}

#[tokio::test]
async fn posts_the_token_authenticated_as_the_client() {
    let stub = Stub::answering(json!({"active": true, "aud": "codehub", "sub": "u1"})).await;

    stub.verifier()
        .verify(&credential("the-bearer-token"))
        .await
        .unwrap();

    let requests = stub.requests.lock().unwrap();
    let request = requests.first().unwrap();
    assert!(request.starts_with("POST /introspect "), "{request}");
    // base64 of `resource-client:resource-secret`
    assert!(
        request.contains("authorization: Basic cmVzb3VyY2UtY2xpZW50OnJlc291cmNlLXNlY3JldA=="),
        "{request}"
    );
    assert!(request.ends_with("token=the-bearer-token"), "{request}");
}

#[tokio::test]
async fn form_urlencodes_the_client_credentials_before_basic_encoding_them() {
    let stub = Stub::answering(json!({"active": true, "aud": "codehub", "sub": "u1"})).await;
    let verifier = IntrospectionIdentityVerification::new(
        &stub.url,
        "cli:ent",
        "p:w%d s",
        "https://configured.example",
        "codehub",
        Duration::from_secs(10),
    )
    .unwrap();

    verifier.verify(&credential("t")).await.unwrap();

    let requests = stub.requests.lock().unwrap();
    let request = requests.first().unwrap();
    // base64 of `cli%3Aent:p%3Aw%25d+s`
    assert!(
        request.contains("authorization: Basic Y2xpJTNBZW50OnAlM0F3JTI1ZCtz"),
        "{request}"
    );
}

#[tokio::test]
async fn accepts_the_audience_as_a_string_or_in_an_array() {
    let one = Stub::answering(json!({"active": true, "aud": "codehub", "sub": "u1"})).await;
    let many = Stub::answering(json!({"active": true, "aud": ["x", "codehub"], "sub": "u1"})).await;
    let other = Stub::answering(json!({"active": true, "aud": ["x"], "sub": "u1"})).await;
    let absent = Stub::answering(json!({"active": true, "sub": "u1"})).await;

    assert!(one.verifier().verify(&credential("t")).await.is_ok());
    assert!(many.verifier().verify(&credential("t")).await.is_ok());
    assert_eq!(
        other.verifier().verify(&credential("t")).await,
        Err(IdentityError::Rejected)
    );
    assert_eq!(
        absent.verifier().verify(&credential("t")).await,
        Err(IdentityError::Rejected)
    );
}

#[tokio::test]
async fn names_the_configured_issuer_where_the_response_has_none() {
    let without = Stub::answering(json!({"active": true, "aud": "codehub", "sub": "u1"})).await;
    let with = Stub::answering(
        json!({"active": true, "aud": "codehub", "sub": "u1", "iss": "https://from.response"}),
    )
    .await;

    let fallback = without.verifier().verify(&credential("t")).await.unwrap();
    let named = with.verifier().verify(&credential("t")).await.unwrap();

    assert_eq!(fallback.identity.issuer(), "https://configured.example");
    assert_eq!(named.identity.issuer(), "https://from.response");
}

/// When the bot tokens of the answers below were issued: when the tests started, since a token
/// with `act` issued ahead of now is refused.
#[cfg(test)]
static IAT: LazyLock<u64> = LazyLock::new(|| {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
});

/// The thumbprint of the key a bot's token is bound to; the verifier reads it and proves nothing.
const JKT: &str = "0ZcOCORZNYy-DWpqq30jZyJGHTN0d2HglBV3uiguA4I";

/// The answer for a bot's token in the shape of ADR 0100, for `owner`: codehub's audience alone,
/// ten minutes, a scope and a DPoP key, with the bot `grn:acme/iam/bot/b` acting.
#[cfg(test)]
fn bot_answer() -> Value {
    json!({
        "active": true,
        "aud": "codehub",
        "sub": "owner",
        "iat": *IAT,
        "exp": *IAT + 600,
        "scope": "codehub:repo.read codehub:repo.write",
        "cnf": {"jkt": JKT},
        "act": {"sub": "grn:acme/iam/bot/b"},
    })
}

#[tokio::test]
async fn verifies_a_bot_token_to_its_owner_with_its_actor_scope_and_key() {
    let stub = Stub::answering(bot_answer()).await;

    let verified = stub.verifier().verify(&credential("t")).await.unwrap();

    assert_eq!(verified.identity.subject(), "owner");
    assert_eq!(verified.binding, Some(Binding::Key(JKT.to_owned())));
    let act = verified.act.unwrap();
    assert_eq!(act.actor().subject(), "grn:acme/iam/bot/b");
    let delegation = act.delegation().unwrap();
    assert!(delegation.scope().names("codehub:repo.write"));
    assert!(!delegation.scope().names("codehub:repo.release"));
    assert_eq!(delegation.expires_at(), *IAT + 600);
}

#[tokio::test]
async fn refuses_a_bot_token_breaking_each_rule_of_adr_0102_and_verifies_it_keeping_them() {
    // The control: the answer keeping every rule verifies.
    let good = Stub::answering(bot_answer()).await;
    assert!(good.verifier().verify(&credential("t")).await.is_ok());

    for (name, member, value) in [
        (
            "an audience beside codehub's",
            "aud",
            json!(["codehub", "other"]),
        ),
        ("codehub's audience in an array", "aud", json!(["codehub"])),
        ("601 seconds", "exp", json!(*IAT + 601)),
        ("no iat", "iat", Value::Null),
        ("issued ten minutes ahead", "iat", json!(*IAT + 600)),
        ("no exp", "exp", Value::Null),
        ("no scope", "scope", Value::Null),
        ("no cnf", "cnf", Value::Null),
        ("a cnf naming no key", "cnf", json!({})),
        (
            "a cnf naming a key and a certificate",
            "cnf",
            json!({"jkt": JKT, "x5t#S256": JKT}),
        ),
    ] {
        let mut answer = bot_answer();
        if value.is_null() {
            answer.as_object_mut().unwrap().remove(member);
        } else {
            answer[member] = value;
        }
        let stub = Stub::answering(answer).await;
        assert_eq!(
            stub.verifier().verify(&credential("t")).await,
            Err(IdentityError::Rejected),
            "{name}"
        );
    }
}

#[tokio::test]
async fn refuses_the_old_service_token_with_act_and_no_scope_or_cnf_for_an_hour() {
    let service = json!({
        "active": true,
        "aud": "codehub",
        "sub": "grn:acme/iam/bot/declaration-1",
        "act": {"sub": "grn:acme/iam/project/site"},
        "iat": *IAT,
        "exp": *IAT + 3600,
    });
    let mut without_act = service.clone();
    without_act.as_object_mut().unwrap().remove("act");
    let refused = Stub::answering(service).await;
    // The control: the same answer without `act` is a bearer token, checked as before.
    let bearer = Stub::answering(without_act).await;

    assert_eq!(
        refused.verifier().verify(&credential("t")).await,
        Err(IdentityError::Rejected)
    );
    let verified = bearer.verifier().verify(&credential("t")).await.unwrap();
    assert_eq!(verified.act, None);
    assert_eq!(verified.binding, None);
}

#[tokio::test]
async fn refuses_a_token_naming_a_bots_run_without_act_and_verifies_it_naming_none() {
    let run = Stub::answering(json!({
        "active": true, "aud": "codehub", "sub": "u1", "bot_run": "run-7",
    }))
    .await;
    let null_run = Stub::answering(json!({
        "active": true, "aud": "codehub", "sub": "u1", "bot_run": null,
    }))
    .await;
    // The control: the same answer naming no run is the principal's own call.
    let own = Stub::answering(json!({"active": true, "aud": "codehub", "sub": "u1"})).await;

    assert_eq!(
        run.verifier().verify(&credential("t")).await,
        Err(IdentityError::Rejected)
    );
    assert_eq!(
        null_run.verifier().verify(&credential("t")).await,
        Err(IdentityError::Rejected)
    );
    assert_eq!(
        own.verifier().verify(&credential("t")).await.unwrap().act,
        None
    );
}

#[tokio::test]
async fn reads_the_key_a_token_without_act_is_bound_to_and_refuses_a_cnf_naming_none() {
    let bound = Stub::answering(json!({
        "active": true, "aud": "codehub", "sub": "u1", "cnf": {"x5t#S256": "certificate"},
    }))
    .await;
    let unprovable = Stub::answering(json!({
        "active": true, "aud": "codehub", "sub": "u1", "cnf": {"jwk": {"kty": "EC"}},
    }))
    .await;

    assert_eq!(
        bound
            .verifier()
            .verify(&credential("t"))
            .await
            .unwrap()
            .binding,
        Some(Binding::Certificate("certificate".to_owned()))
    );
    assert_eq!(
        unprovable.verifier().verify(&credential("t")).await,
        Err(IdentityError::Rejected)
    );
}

#[tokio::test]
async fn keeps_the_outermost_act_as_the_actor_with_its_chain_device_and_run() {
    let mut answer = bot_answer();
    answer["client_id"] = json!("grn:acme/iam/device/d1");
    answer["bot_run"] = json!("run-7");
    answer["act"] = json!({
        "sub": "grn:acme/iam/bot/b2",
        "act": {"iss": "https://earlier.example", "sub": "grn:acme/iam/bot/b1"},
    });
    let stub = Stub::answering(answer).await;

    let verified = stub.verifier().verify(&credential("t")).await.unwrap();

    // The principal stays the owner; the bot is beside it, its issuer the token's where `act`
    // names none.
    assert_eq!(verified.identity.subject(), "owner");
    let act = verified.act.unwrap();
    assert_eq!(act.actor().issuer(), "https://configured.example");
    assert_eq!(act.actor().subject(), "grn:acme/iam/bot/b2");
    assert_eq!(act.chain().len(), 1);
    assert_eq!(act.chain()[0].issuer(), "https://earlier.example");
    assert_eq!(act.chain()[0].subject(), "grn:acme/iam/bot/b1");
    assert_eq!(act.device(), Some("grn:acme/iam/device/d1"));
    assert_eq!(act.run(), Some("run-7"));
}

#[tokio::test]
async fn rejects_a_malformed_act_and_accepts_the_same_answer_without_one() {
    let mut answer = bot_answer();
    answer["client_id"] = json!(7);
    // The controls: the answer is accepted with a well-formed `act`, and without one, a client id
    // that is no string unrecorded, as before `act` was read.
    let with = Stub::answering(answer.clone()).await;
    assert!(
        with.verifier()
            .verify(&credential("t"))
            .await
            .unwrap()
            .act
            .is_some()
    );
    let mut without_act = answer.clone();
    without_act.as_object_mut().unwrap().remove("act");
    let without = Stub::answering(without_act).await;
    assert_eq!(
        without
            .verifier()
            .verify(&credential("t"))
            .await
            .unwrap()
            .act,
        None
    );
    for (name, act) in [
        ("not an object", json!("grn:acme/iam/bot/b")),
        ("null", Value::Null),
        ("no sub", json!({"iss": "https://configured.example"})),
        ("sub not a string", json!({"sub": 7})),
        ("empty sub", json!({"sub": ""})),
        ("iss not a string", json!({"sub": "b", "iss": 7})),
        ("iss null", json!({"sub": "b", "iss": null})),
        ("sub with a line break", json!({"sub": "b\nforged"})),
        (
            "nested sub with a control character",
            json!({"sub": "b", "act": {"sub": "a\u{0}"}}),
        ),
        ("nested not an object", json!({"sub": "b", "act": "a"})),
        ("nested without sub", json!({"sub": "b", "act": {}})),
    ] {
        let mut malformed = answer.clone();
        malformed["act"] = act;
        let stub = Stub::answering(malformed).await;
        assert_eq!(
            stub.verifier().verify(&credential("t")).await,
            Err(IdentityError::Rejected),
            "{name}"
        );
    }
}

/// An answer whose `act`, or whose `client_id`, nests `depth` objects, beyond the depth the JSON
/// parser descends to where `depth` is over 128.
#[cfg(test)]
fn nested(member: &str, depth: usize) -> String {
    let inner = format!(
        "{}{{\"sub\":\"b\"}}{}",
        "{\"sub\":\"b\",\"act\":".repeat(depth - 1),
        "}".repeat(depth - 1)
    );
    let act = if member == "act" {
        inner.clone()
    } else {
        r#"{"sub":"b"}"#.to_owned()
    };
    let client_id = if member == "client_id" {
        inner
    } else {
        r#""d1""#.to_owned()
    };
    format!(
        r#"{{"active":true,"aud":"codehub","sub":"owner","iat":{iat},"exp":{exp},"scope":"codehub:repo.read","cnf":{{"jkt":"{JKT}"}},"act":{act},"client_id":{client_id}}}"#,
        iat = *IAT,
        exp = *IAT + 600
    )
}

#[tokio::test]
async fn rejects_an_act_nested_deeper_than_the_parser_descends() {
    let deep = Stub::start("200 OK", &nested("act", 200)).await;
    // The control: an `act` nested a few levels is read whole.
    let shallow = Stub::start("200 OK", &nested("act", 3)).await;

    assert_eq!(
        deep.verifier().verify(&credential("t")).await,
        Err(IdentityError::Rejected)
    );
    let act = shallow
        .verifier()
        .verify(&credential("t"))
        .await
        .unwrap()
        .act
        .unwrap();
    assert_eq!(act.chain().len(), 2);
    assert_eq!(act.device(), Some("d1"));
}

#[tokio::test]
async fn leaves_a_client_id_nested_deeper_than_the_parser_descends_unrecorded() {
    let deep = Stub::start("200 OK", &nested("client_id", 200)).await;

    let act = deep
        .verifier()
        .verify(&credential("t"))
        .await
        .unwrap()
        .act
        .unwrap();

    assert_eq!(act.actor().subject(), "b");
    assert_eq!(act.device(), None);
}

#[tokio::test]
async fn rejects_an_inactive_token_and_one_without_a_subject() {
    let inactive = Stub::answering(json!({"active": false, "aud": "codehub", "sub": "u1"})).await;
    let no_subject = Stub::answering(json!({"active": true, "aud": "codehub"})).await;

    assert_eq!(
        inactive.verifier().verify(&credential("t")).await,
        Err(IdentityError::Rejected)
    );
    assert_eq!(
        no_subject.verifier().verify(&credential("t")).await,
        Err(IdentityError::Rejected)
    );
}

#[tokio::test]
async fn fails_on_a_non_success_status_and_an_unparsable_body() {
    let refused = Stub::start(
        "500 Internal Server Error",
        r#"{"active":true,"aud":"codehub","sub":"u1"}"#,
    )
    .await;
    let garbled = Stub::start("200 OK", "not json").await;
    let no_active = Stub::answering(json!({"aud": "codehub", "sub": "u1"})).await;

    for stub in [refused, garbled, no_active] {
        let result = stub.verifier().verify(&credential("t")).await;
        assert!(
            matches!(result, Err(IdentityError::Backend(_))),
            "{result:?}"
        );
    }
}

#[tokio::test]
async fn fails_where_the_endpoint_is_unreachable() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/introspect", listener.local_addr().unwrap());
    drop(listener);
    let verifier = IntrospectionIdentityVerification::new(
        &url,
        "c",
        "s",
        "https://i.example",
        "codehub",
        Duration::from_secs(10),
    )
    .unwrap();

    let result = verifier.verify(&credential("t")).await;

    assert!(
        matches!(result, Err(IdentityError::Backend(_))),
        "{result:?}"
    );
}
