//! The provider's routes, in process: discovery, the keys, the device flow through the token
//! endpoint, introspection and the probes.

#[cfg(test)]
pub mod common;

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::http::StatusCode;
use common::{
    INTROSPECTION, ISSUER, NOW, Stalled, UNREACHED, basic, get, harness, harness_over, post, send,
};
use login::domain::provider::device::Decision;
use login::domain::provider::id::{ID_RANDOM_BYTES, Subject};
use login::port::driving::provider::device_flow::DeviceFlow;
use login_adapter_http::{Bounds, NotReady};
use serde_json::{Value, json};

/// The form `ch` polls with `device_code`.
#[cfg(test)]
fn poll(device_code: &str) -> String {
    format!(
        "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code&client_id=ch&device_code={device_code}"
    )
}

#[tokio::test]
async fn discovery_names_the_served_endpoints_under_the_issuer() {
    let harness = harness();

    let answer = send(&harness.router, get("/.well-known/openid-configuration")).await;

    assert_eq!(answer.status, StatusCode::OK);
    let document = answer.json();
    assert_eq!(document["issuer"], json!(ISSUER));
    assert_eq!(
        document["jwks_uri"],
        json!(format!("{ISSUER}/.well-known/jwks.json"))
    );
    assert_eq!(
        document["token_endpoint"],
        json!(format!("{ISSUER}/oauth/token"))
    );
    assert_eq!(
        document["device_authorization_endpoint"],
        json!(format!("{ISSUER}/oauth/device_authorization"))
    );
    assert_eq!(
        document["revocation_endpoint"],
        json!(format!("{ISSUER}/oauth/revoke"))
    );
    assert_eq!(
        document["introspection_endpoint"],
        json!(format!("{ISSUER}/oauth/introspect"))
    );
    assert_eq!(
        document["code_challenge_methods_supported"],
        json!(["S256"])
    );
    assert_eq!(
        document["authorization_endpoint"],
        json!(format!("{ISSUER}/authorize"))
    );
    assert_eq!(document["response_types_supported"], json!(["code"]));
    assert_eq!(document["subject_types_supported"], json!(["public"]));
    assert_eq!(
        document["id_token_signing_alg_values_supported"],
        json!(["ES256"])
    );
    assert_eq!(
        document["scopes_supported"],
        json!(["openid", "profile", "offline_access"])
    );
    assert_eq!(
        document["grant_types_supported"],
        json!([
            "authorization_code",
            "urn:ietf:params:oauth:grant-type:device_code",
            "refresh_token"
        ])
    );
    for claim in ["auth_time", "name", "nonce"] {
        assert!(
            document["claims_supported"]
                .as_array()
                .unwrap()
                .contains(&json!(claim)),
            "{claim}"
        );
    }
    assert_eq!(document["request_uri_parameter_supported"], json!(false));
}

#[tokio::test]
async fn the_keys_are_served_with_how_long_they_may_be_cached() {
    let harness = harness();

    let answer = send(&harness.router, get("/.well-known/jwks.json")).await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.json()["keys"][0]["kid"], json!("k-1"));
    assert_eq!(
        answer
            .headers
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("public, max-age=300")
    );
}

#[tokio::test]
async fn a_device_flow_ends_in_a_bearer_token_that_introspects_as_active() {
    let harness = harness();
    let router = &harness.router;

    let started = send(
        router,
        post(
            "/oauth/device_authorization",
            "client_id=ch&scope=openid",
            None,
        ),
    )
    .await;
    assert_eq!(started.status, StatusCode::OK);
    let started = started.json();
    let device_code = started["device_code"].as_str().unwrap().to_owned();
    let user_code = started["user_code"].as_str().unwrap().to_owned();
    assert_eq!(
        started["verification_uri"],
        json!(format!("{ISSUER}/device"))
    );
    assert_eq!(
        (started["expires_in"].clone(), started["interval"].clone()),
        (json!(600), json!(5))
    );

    let pending = send(router, post("/oauth/token", &poll(&device_code), None)).await;
    assert_eq!(pending.status, StatusCode::BAD_REQUEST);
    assert_eq!(pending.json(), json!({ "error": "authorization_pending" }));

    let subject = Subject::new_v7(1_766_000_000_000, [3; ID_RANDOM_BYTES]);
    harness
        .provider
        .decide(&user_code, Decision::Approve(subject), NOW)
        .await
        .unwrap();
    harness.now.store(NOW + 5, Ordering::SeqCst);
    let issued = send(router, post("/oauth/token", &poll(&device_code), None)).await;
    assert_eq!(issued.status, StatusCode::OK);
    assert_eq!(
        issued
            .headers
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );
    let issued = issued.json();
    assert_eq!(issued["token_type"], json!("Bearer"));
    assert_eq!(issued["expires_in"], json!(3_600));
    assert_eq!(issued["scope"], json!("openid"));
    assert_eq!(issued.get("refresh_token"), None);
    assert!(issued["id_token"].is_string(), "{issued}");

    let token = issued["access_token"].as_str().unwrap();
    let introspected = send(
        router,
        post(
            "/oauth/introspect",
            &format!("token={token}"),
            Some(&basic(INTROSPECTION.0, INTROSPECTION.1)),
        ),
    )
    .await;
    assert_eq!(introspected.status, StatusCode::OK);
    let introspected = introspected.json();
    assert_eq!(introspected["active"], json!(true));
    assert_eq!(introspected["sub"], json!(subject.to_string()));
    assert_eq!(introspected["aud"], json!("codehub"));
    assert_eq!(introspected["iss"], json!(ISSUER));
    assert_eq!(introspected["client_id"], json!("ch"));
    assert_eq!(introspected["exp"], json!(NOW + 5 + 3_600));
}

#[tokio::test]
async fn a_revoked_refresh_token_is_refused_and_another_clients_is_answered_the_same() {
    let harness = harness();
    let router = &harness.router;
    let started = send(
        router,
        post(
            "/oauth/device_authorization",
            "client_id=ch&scope=openid+offline_access",
            None,
        ),
    )
    .await
    .json();
    harness
        .provider
        .decide(
            started["user_code"].as_str().unwrap(),
            Decision::Approve(Subject::new_v7(1_766_000_000_000, [3; ID_RANDOM_BYTES])),
            NOW,
        )
        .await
        .unwrap();
    let device_code = started["device_code"].as_str().unwrap();
    let issued = send(router, post("/oauth/token", &poll(device_code), None)).await;
    let mut token = issued.json()["refresh_token"].as_str().unwrap().to_owned();

    for (client_id, status) in [
        ("codehub-web", StatusCode::OK),
        ("ch", StatusCode::BAD_REQUEST),
    ] {
        let body = format!("token={token}&token_type_hint=refresh_token&client_id={client_id}");
        let revoked = send(router, post("/oauth/revoke", &body, None)).await;
        assert_eq!(revoked.status, StatusCode::OK, "{client_id}");
        assert_eq!(revoked.text, "", "{client_id}");

        let refresh = format!("grant_type=refresh_token&client_id=ch&refresh_token={token}");
        let refreshed = send(router, post("/oauth/token", &refresh, None)).await;
        assert_eq!(refreshed.status, status, "{client_id}");
        if let Some(next) = refreshed.json()["refresh_token"].as_str() {
            token = next.to_owned();
        }
    }

    let refused = send(router, post("/oauth/revoke", "client_id=ch", None)).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert_eq!(refused.json()["error"], json!("invalid_request"));
}

#[tokio::test]
async fn introspection_answers_an_unknown_token_inactive_and_nothing_more() {
    let harness = harness();

    let answer = send(
        &harness.router,
        post(
            "/oauth/introspect",
            "token=not-issued",
            Some(&basic(INTROSPECTION.0, INTROSPECTION.1)),
        ),
    )
    .await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.json(), json!({ "active": false }));
}

#[tokio::test]
async fn introspection_is_refused_without_the_clients_credentials() {
    let harness = harness();
    let router = &harness.router;

    for authorization in [
        None,
        Some(basic(INTROSPECTION.0, "wrong")),
        Some("Bearer x".to_owned()),
    ] {
        let answer = send(
            router,
            post("/oauth/introspect", "token=t", authorization.as_deref()),
        )
        .await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            answer
                .headers
                .get("www-authenticate")
                .and_then(|value| value.to_str().ok()),
            Some("Basic realm=\"login\"")
        );
    }
    let authenticated = send(
        router,
        post(
            "/oauth/introspect",
            "token=t",
            Some(&basic(INTROSPECTION.0, INTROSPECTION.1)),
        ),
    )
    .await;
    assert_eq!(authenticated.status, StatusCode::OK);
}

#[tokio::test]
async fn a_token_request_with_no_unknown_or_repeated_parameters_is_refused() {
    let harness = harness();
    let router = &harness.router;
    let error = |answer: &common::Answer| answer.json()["error"].clone();

    let unknown = send(
        router,
        post("/oauth/token", "grant_type=password&client_id=ch", None),
    )
    .await;
    assert_eq!(error(&unknown), json!("unsupported_grant_type"));
    let missing = send(router, post("/oauth/token", "client_id=ch", None)).await;
    assert_eq!(error(&missing), json!("invalid_request"));
    let repeated = send(
        router,
        post("/oauth/token", &format!("{}&client_id=ch", poll("x")), None),
    )
    .await;
    assert_eq!(error(&repeated), json!("invalid_request"));
    let empty_client = send(
        router,
        post(
            "/oauth/token",
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code&client_id=&device_code=x",
            None,
        ),
    )
    .await;
    assert_eq!(
        empty_client.json(),
        json!({ "error": "invalid_request", "error_description": "client_id is required" })
    );

    let unknown_code = send(router, post("/oauth/token", &poll("x"), None)).await;
    assert_eq!(unknown_code.status, StatusCode::BAD_REQUEST);
    assert_eq!(error(&unknown_code), json!("invalid_grant"));
}

#[tokio::test]
async fn the_device_authorization_endpoint_refuses_an_unknown_client_and_scope() {
    let harness = harness();
    let router = &harness.router;
    let error = |answer: common::Answer| answer.json()["error"].clone();

    assert_eq!(
        error(
            send(
                router,
                post("/oauth/device_authorization", "client_id=web", None)
            )
            .await
        ),
        json!("invalid_client")
    );
    assert_eq!(
        error(
            send(
                router,
                post(
                    "/oauth/device_authorization",
                    "client_id=ch&scope=email",
                    None
                )
            )
            .await
        ),
        json!("invalid_scope")
    );
    assert_eq!(
        error(
            send(
                router,
                post("/oauth/device_authorization", "scope=openid", None)
            )
            .await
        ),
        json!("invalid_request")
    );
    let started = send(
        router,
        post("/oauth/device_authorization", "client_id=ch", None),
    )
    .await;
    assert_eq!(started.status, StatusCode::OK);
    assert!(matches!(started.json()["device_code"], Value::String(_)));
}

#[tokio::test]
async fn a_device_authorization_over_its_addresss_limit_is_answered_429_and_keeps_nothing() {
    let harness = harness();
    let start = || post("/oauth/device_authorization", "client_id=ch", None);
    for _ in 0..30 {
        assert_eq!(send(&harness.router, start()).await.status, StatusCode::OK);
    }

    let limited = send(&harness.router, start()).await;

    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(limited.headers.get("retry-after").unwrap(), "600");
    let limited = limited.json();
    assert_eq!(limited["error"], json!("temporarily_unavailable"));
    assert_eq!(limited.get("device_code"), None);
}

#[tokio::test]
async fn readiness_answers_503_with_the_reason_while_a_dependency_does_not_answer() {
    let harness = harness();
    let router = &harness.router;
    assert_eq!(send(router, get("/readyz")).await.status, StatusCode::OK);

    *harness.readiness.0.lock().unwrap() = Some(NotReady("schema login is older than this binary"));
    let answer = send(router, get("/readyz")).await;

    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(answer.text, "schema login is older than this binary");
    assert_eq!(send(router, get("/healthz")).await.status, StatusCode::OK);
    assert_eq!(
        send(router, get("/v1/principal")).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_request_past_the_most_in_flight_is_answered_503_and_the_probes_still_answer() {
    let signer = Arc::new(Stalled::default());
    let harness = harness_over(
        signer.clone(),
        Bounds {
            max_in_flight: NonZeroUsize::MIN,
            ..UNREACHED
        },
    );
    let router = harness.router.clone();
    let stalled = tokio::spawn(async move { send(&router, get("/.well-known/jwks.json")).await });
    signer.asked.notified().await;

    let turned_away = send(&harness.router, get("/sign-in")).await;
    assert_eq!(turned_away.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        turned_away
            .headers
            .get("retry-after")
            .and_then(|value| value.to_str().ok()),
        Some("1")
    );
    assert_eq!(
        send(&harness.router, get("/healthz")).await.status,
        StatusCode::OK
    );
    assert_eq!(
        send(&harness.router, get("/readyz")).await.status,
        StatusCode::OK
    );

    stalled.abort();
    let _ = stalled.await;
    assert_eq!(
        send(&harness.router, get("/sign-in")).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_request_that_takes_too_long_is_answered_503() {
    let harness = harness_over(
        Arc::new(Stalled::default()),
        Bounds {
            request_timeout: Duration::from_millis(50),
            ..UNREACHED
        },
    );

    let answer = tokio::time::timeout(
        Duration::from_secs(10),
        send(&harness.router, get("/.well-known/jwks.json")),
    )
    .await
    .expect("the routes answer within their bound");

    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(answer.text, "the request took too long");
}
