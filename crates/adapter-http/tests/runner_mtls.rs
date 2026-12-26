//! The runner API over SPIFFE mTLS (ADR 0093, issue #436): a runner registered by its SPIFFE ID,
//! answered by the workload its connection's certificate names, and a bearer token refused where
//! runners call over mTLS only.

#[cfg(test)]
pub mod common;

use adapter_http::{ApiState, RunnerSettings, Workload};
use app::domain::organisation::spiffe::SpiffeId;
use app::use_case::organisation::administration::Administration;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use common::{Api, send, state};
use serde_json::{Value, json};
use tower::ServiceExt;

/// The SPIFFE ID of the runner the tests register.
const LINUX: &str = "spiffe://example.org/runner/linux";

/// Lands a check file in acme's repository `app` defining one blocking check `lint` wanting
/// `linux`, so that a claim finds its job.
#[cfg(test)]
async fn landed_with_a_check(api: &Api, ada: &str) {
    landed_in(api, ada, "acme").await;
}

/// Lands, in `org`'s repository `app`, a check file defining one blocking check `lint` wanting
/// `linux`, so that a claim finds its job.
#[cfg(test)]
async fn landed_in(api: &Api, token: &str, org: &str) {
    api.repository(token, org).await;
    api.stage(token, org, "d", "src/a.txt", "one\n").await;
    api.stage(
        token,
        org,
        "d",
        ".codehub/checks.toml",
        &api.checks_file(&[("lint", &["linux"])]),
    )
    .await;
    let landed = api.land(token, org, "d").await;
    assert_eq!(landed.status, StatusCode::OK, "{}", landed.body);
}

/// Sends a claim to `router` from the workload `id`, as the mTLS listener marks its requests, or
/// from no workload, with `token` as its bearer token where given.
#[cfg(test)]
async fn claim(router: Router, id: Option<&str>, token: Option<&str>) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(Method::POST)
        .uri("/v1/runner/jobs/claim");
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let mut request = request.body(Body::from("{}")).unwrap();
    if let Some(id) = id {
        request
            .extensions_mut()
            .insert(Workload(id.parse::<SpiffeId>().unwrap()));
    }
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, body)
}

/// The state of `api`'s adapters, with a runner's bearer token taken or not as `bearer` says.
#[cfg(test)]
fn state_with_bearer(api: &Api, bearer: bool) -> ApiState {
    let state = state(&api.stores, Administration::BuiltIn);
    ApiState {
        settings: RunnerSettings {
            bearer,
            ..state.settings
        },
        ..state
    }
}

#[tokio::test]
async fn registers_a_runner_by_its_spiffe_id_and_answers_that_workload_over_mtls() {
    let api = Api::new();
    let ada = api.token("ada");
    landed_with_a_check(&api, &ada).await;
    let registered = api
        .post(
            "/v1/orgs/acme/runners",
            &ada,
            json!({"spiffe_id": LINUX, "labels": ["linux"]}),
        )
        .await;
    assert_eq!(
        registered.status,
        StatusCode::CREATED,
        "{}",
        registered.body
    );
    let listed = api.get("/v1/orgs/acme/runners", &ada).await;
    let principal = listed.body["runners"][0]["principal"].as_str().unwrap();
    assert_ne!(principal, api.principal_id("ada").await);
    let mtls =
        adapter_http::runner_router_with_runner_mtls(state_with_bearer(&api, true)).runner_mtls;

    let (status, body) = claim(mtls.clone(), Some(LINUX), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["id"].as_u64().is_some(), "{body}");

    // Another workload of the trust domain, and no workload at all, are refused.
    let (other, _) = claim(
        mtls.clone(),
        Some("spiffe://example.org/runner/other"),
        None,
    )
    .await;
    assert_eq!(other, StatusCode::UNAUTHORIZED);
    let (none, _) = claim(mtls.clone(), None, None).await;
    assert_eq!(none, StatusCode::UNAUTHORIZED);
    // The mTLS router answers the runner routes alone.
    for uri in ["/v1/principal", "/readyz", "/v1/job/checks"] {
        let reply = send(mtls.clone(), Method::GET, uri, Some(&ada), None).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{uri}");
    }
}

#[tokio::test]
async fn another_organisation_may_not_register_a_workload_granted_to_acme_nor_reach_its_claim() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    landed_with_a_check(&api, &ada).await;
    landed_in(&api, &bob, "globex").await;

    let refused = api
        .post(
            "/v1/orgs/globex/runners",
            &bob,
            json!({"spiffe_id": LINUX, "labels": ["linux"]}),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(
        api.get("/v1/orgs/globex/runners", &bob).await.body["runners"],
        json!([])
    );
    // The control: acme, which the workload is granted to, registers it.
    let registered = api
        .post(
            "/v1/orgs/acme/runners",
            &ada,
            json!({"spiffe_id": LINUX, "labels": ["linux"]}),
        )
        .await;
    assert_eq!(
        registered.status,
        StatusCode::CREATED,
        "{}",
        registered.body
    );
    // Once it is registered, globex is answered as before.
    let again = api
        .post(
            "/v1/orgs/globex/runners",
            &bob,
            json!({"spiffe_id": LINUX, "labels": ["linux"]}),
        )
        .await;
    assert_eq!(again.status, StatusCode::FORBIDDEN, "{}", again.body);
    assert_eq!(again.body, refused.body);

    let mtls =
        adapter_http::runner_router_with_runner_mtls(state_with_bearer(&api, true)).runner_mtls;
    let (status, job) = claim(mtls.clone(), Some(LINUX), None).await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert_eq!(job["organisation"], "acme", "{job}");
    // globex's job, which wants the same label, is not the runner's to claim.
    let (none, body) = claim(mtls, Some(LINUX), None).await;
    assert_eq!(none, StatusCode::NO_CONTENT, "{body}");
}

#[tokio::test]
async fn a_runner_is_named_by_exactly_one_of_a_principal_and_a_spiffe_id() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let bot = api.principal_id("bot").await;
    for body in [
        json!({"principal": bot, "spiffe_id": LINUX, "labels": []}),
        json!({"labels": []}),
        json!({"spiffe_id": "https://example.org/runner", "labels": []}),
    ] {
        let reply = api.post("/v1/orgs/acme/runners", &ada, body.clone()).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{body}");
    }
    assert_eq!(
        api.get("/v1/orgs/acme/runners", &ada).await.body["runners"],
        json!([])
    );
    // The control: each of the two alone registers.
    for body in [
        json!({"principal": bot, "labels": []}),
        json!({"spiffe_id": LINUX, "labels": []}),
    ] {
        let reply = api.post("/v1/orgs/acme/runners", &ada, body.clone()).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{body}: {}", reply.body);
    }
}

#[tokio::test]
async fn refuses_a_runners_bearer_token_where_runners_call_over_mtls_only() {
    let api = Api::new();
    let ada = api.token("ada");
    landed_with_a_check(&api, &ada).await;
    let registered = api
        .post(
            "/v1/orgs/acme/runners",
            &ada,
            json!({"principal": api.principal_id("bot").await, "labels": ["linux"]}),
        )
        .await;
    assert_eq!(
        registered.status,
        StatusCode::CREATED,
        "{}",
        registered.body
    );
    let bot = api.token("bot");

    let only = adapter_http::router(state_with_bearer(&api, false));
    let (refused, body) = claim(only.clone(), None, Some(&bot)).await;
    assert_eq!(refused, StatusCode::UNAUTHORIZED, "{body}");
    // The user API still takes the token.
    let principal = send(only, Method::GET, "/v1/principal", Some(&bot), None).await;
    assert_eq!(principal.status, StatusCode::OK);

    // The control: where bearer tokens are taken, the same claim finds the job.
    let taking = adapter_http::router(state_with_bearer(&api, true));
    let (status, body) = claim(taking, None, Some(&bot)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}
