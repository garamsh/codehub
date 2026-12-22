//! The npm registries through the router, with the bodies the npm client sends (ADR 0109).

#[cfg(test)]
pub mod common;

use app::domain::registry::package::TarballDigest;
use app::use_case::access::administration::Administration;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use common::{Api, NPM_PUBLISH_LIMIT, router};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tower::ServiceExt;

const KIT: &str = "/v1/npm/acme/@acme%2fkit";

#[cfg(test)]
fn integrity(tarball: &[u8]) -> String {
    format!(
        "sha512-{}",
        STANDARD.encode(TarballDigest::of(tarball).as_bytes())
    )
}

#[cfg(test)]
/// What `npm publish` sends for `version` of `@acme/kit`, its `repository` as given.
fn publication(version: &str, repository: Value, tarball: &[u8]) -> Value {
    json!({
        "_id": "@acme/kit",
        "name": "@acme/kit",
        "description": "a kit",
        "dist-tags": { "latest": version },
        "versions": {
            version: {
                "name": "@acme/kit",
                "version": version,
                "repository": repository,
                "_id": format!("@acme/kit@{version}"),
                "dist": {
                    "integrity": integrity(tarball),
                    "shasum": "ignored",
                    "tarball": format!("http://codehub.test/v1/npm/acme/@acme/kit/-/kit-{version}.tgz"),
                },
            },
        },
        "access": null,
        "_attachments": {
            format!("@acme/kit-{version}.tgz"): {
                "content_type": "application/octet-stream",
                "data": STANDARD.encode(tarball),
                "length": tarball.len(),
            },
        },
    })
}

#[cfg(test)]
fn repository() -> Value {
    json!({ "type": "git", "url": "git+https://codehub.test/acme/app.git" })
}

#[cfg(test)]
/// Sends `body` as it is, and answers the status and the bytes.
async fn raw(
    api: &Api,
    method: Method,
    uri: &str,
    token: &str,
    body: Vec<u8>,
) -> (StatusCode, Vec<u8>) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    let response = router(&api.stores, Administration::BuiltIn)
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, bytes.to_vec())
}

#[tokio::test]
async fn a_published_version_is_installed_from_the_packument_and_its_tarball() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;

    let published = api
        .put(KIT, &ada, publication("1.0.0", repository(), b"tarball"))
        .await;
    assert_eq!(published.status, StatusCode::CREATED, "{}", published.body);

    let read = api.get(KIT, &ada).await;
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.body["name"], "@acme/kit");
    assert_eq!(read.body["dist-tags"], json!({ "latest": "1.0.0" }));
    let manifest = &read.body["versions"]["1.0.0"];
    assert_eq!(manifest["repository"], repository());
    assert_eq!(
        manifest["dist"],
        json!({
            "tarball": "https://codehub.test/v1/npm/acme/@acme/kit/-/kit-1.0.0.tgz",
            "integrity": integrity(b"tarball"),
        })
    );
    assert_eq!(read.body["time"]["1.0.0"], "2023-11-14T22:13:20Z");
    // The scope's `/` may come unencoded, as the tarball's URL has it.
    let tarball = raw(
        &api,
        Method::GET,
        "/v1/npm/acme/@acme/kit/-/kit-1.0.0.tgz",
        &ada,
        Vec::new(),
    )
    .await;
    assert_eq!(tarball, (StatusCode::OK, b"tarball".to_vec()));
    let tags = api
        .get("/v1/npm/acme/-/package/@acme%2fkit/dist-tags", &ada)
        .await;
    assert_eq!(tags.body, json!({ "latest": "1.0.0" }));
}

#[tokio::test]
async fn a_refusal_says_why_in_the_member_npm_prints() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;

    let unauthenticated = api.send(Method::GET, KIT, None, None).await;
    assert_eq!(unauthenticated.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        unauthenticated.body["error"],
        unauthenticated.body["detail"]
    );

    let mut without = publication("1.0.0", repository(), b"tarball");
    without["versions"]["1.0.0"]
        .as_object_mut()
        .unwrap()
        .remove("repository");
    let refused = api.put(KIT, &ada, without).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    let error = refused.body["error"].as_str().unwrap();
    assert!(
        error.contains("https://codehub.test/<organisation>/<repository>"),
        "{error}"
    );

    let elsewhere = api
        .put(
            KIT,
            &ada,
            publication(
                "1.0.0",
                json!("https://elsewhere.test/acme/app"),
                b"tarball",
            ),
        )
        .await;
    assert_eq!(elsewhere.status, StatusCode::BAD_REQUEST);

    let mut tampered = publication("1.0.0", repository(), b"tarball");
    tampered["versions"]["1.0.0"]["dist"]["integrity"] = json!(integrity(b"other"));
    assert_eq!(
        api.put(KIT, &ada, tampered).await.status,
        StatusCode::BAD_REQUEST
    );

    // Control: the same publication with its repository is published, once.
    let string_form = json!("https://codehub.test/acme/app");
    assert_eq!(
        api.put(
            KIT,
            &ada,
            publication("1.0.0", string_form.clone(), b"tarball")
        )
        .await
        .status,
        StatusCode::CREATED
    );
    let again = api
        .put(KIT, &ada, publication("1.0.0", string_form, b"other"))
        .await;
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert!(again.body["error"].is_string());

    let missing = api.get("/v1/npm/acme/@acme%2fnothing", &ada).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert!(missing.body["error"].is_string());
}

#[tokio::test]
async fn a_published_version_is_neither_deprecated_nor_unpublished() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    assert_eq!(
        api.put(KIT, &ada, publication("1.0.0", repository(), b"tarball"))
            .await
            .status,
        StatusCode::CREATED
    );

    // `npm deprecate` writes the packument back with no attachment.
    let mut deprecated = api.get(KIT, &ada).await.body;
    deprecated["versions"]["1.0.0"]["deprecated"] = json!("do not use");
    assert_eq!(
        api.put(KIT, &ada, deprecated).await.status,
        StatusCode::METHOD_NOT_ALLOWED
    );
    for (method, uri) in [
        (Method::PUT, format!("{KIT}/-rev/1-abc")),
        (Method::DELETE, format!("{KIT}/-rev/1-abc")),
        (
            Method::DELETE,
            "/v1/npm/acme/@acme%2fkit/kit/-/kit-1.0.0.tgz/-rev/1-abc".to_owned(),
        ),
    ] {
        let reply = api.send(method, &uri, Some(&ada), Some(json!({}))).await;
        assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED, "{uri}");
    }
    assert_eq!(
        api.get(KIT, &ada).await.body["versions"]["1.0.0"]["deprecated"],
        Value::Null
    );
}

#[tokio::test]
async fn dist_tags_are_moved_with_a_version_as_a_json_string() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    for version in ["1.0.0", "1.1.0"] {
        assert_eq!(
            api.put(
                KIT,
                &ada,
                publication(version, repository(), version.as_bytes())
            )
            .await
            .status,
            StatusCode::CREATED
        );
    }
    let tag = "/v1/npm/acme/-/package/@acme%2fkit/dist-tags/stable";

    assert_eq!(
        raw(&api, Method::PUT, tag, &ada, b"\"1.0.0\"".to_vec())
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        raw(&api, Method::PUT, tag, &ada, b"\"9.9.9\"".to_vec())
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        api.get("/v1/npm/acme/-/package/@acme%2fkit/dist-tags", &ada)
            .await
            .body,
        json!({ "latest": "1.1.0", "stable": "1.0.0" })
    );
    assert_eq!(
        api.send(Method::DELETE, tag, Some(&ada), None).await.status,
        StatusCode::OK
    );
    assert_eq!(
        api.send(
            Method::DELETE,
            "/v1/npm/acme/-/package/@acme%2fkit/dist-tags/latest",
            Some(&ada),
            None
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        api.get("/v1/npm/acme/-/package/@acme%2fkit/dist-tags", &ada)
            .await
            .body,
        json!({ "latest": "1.1.0" })
    );
}

#[tokio::test]
async fn a_publication_is_read_up_to_the_registrys_limit_and_not_the_apis() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    // Larger than the API's limit of a mebibyte a body, smaller than the registry's.
    let tarball = vec![7_u8; 2 << 20];
    let body = publication("1.0.0", repository(), &tarball).to_string();
    assert!(body.len() > 1 << 20 && body.len() < NPM_PUBLISH_LIMIT);
    assert_eq!(
        raw(&api, Method::PUT, KIT, &ada, body.into_bytes()).await.0,
        StatusCode::CREATED
    );

    let tarball = vec![7_u8; NPM_PUBLISH_LIMIT];
    let body = publication("1.1.0", repository(), &tarball).to_string();
    let (status, bytes) = raw(&api, Method::PUT, KIT, &ada, body.into_bytes()).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    let refused: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(refused["error"].is_string());
}

#[cfg(test)]
/// A body that sends `first` and then never ends, and says once it has been read from.
fn endless(first: &[u8]) -> (Body, Arc<AtomicBool>) {
    let read = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&read);
    let first = axum::body::Bytes::copy_from_slice(first);
    let chunks = futures_util::stream::once(async move {
        flag.store(true, Ordering::SeqCst);
        Ok::<_, Infallible>(first)
    })
    .chain(futures_util::stream::pending());
    (Body::from_stream(chunks), read)
}

#[cfg(test)]
fn publishing(token: &str, body: Body) -> Request<Body> {
    Request::builder()
        .method(Method::PUT)
        .uri(KIT)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body)
        .unwrap()
}

#[tokio::test]
async fn a_publication_beyond_those_read_at_once_is_answered_503_unread() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let (slow, started) = endless(b"{");
    let held = tokio::spawn(api.router().oneshot(publishing(&ada, slow)));
    while !started.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let (second, read) = endless(b"{");
    let refused = api
        .router()
        .oneshot(publishing(&ada, second))
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(refused.headers()[header::RETRY_AFTER], "5");
    assert!(!read.load(Ordering::SeqCst));
    let body: Value =
        serde_json::from_slice(&to_bytes(refused.into_body(), 1 << 16).await.unwrap()).unwrap();
    assert!(body["error"].is_string());

    // Control: once the first is gone, its place is given back.
    held.abort();
    let _ = held.await;
    assert_eq!(
        api.put(KIT, &ada, publication("1.0.0", repository(), b"tarball"))
            .await
            .status,
        StatusCode::CREATED
    );
}

#[tokio::test]
async fn a_caller_who_may_not_publish_a_bound_name_is_answered_before_the_body_is_read() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;
    assert_eq!(
        api.put(KIT, &ada, publication("1.0.0", repository(), b"tarball"))
            .await
            .status,
        StatusCode::CREATED
    );

    let (body, read) = endless(b"{");
    let refused = tokio::time::timeout(
        Duration::from_secs(10),
        api.router().oneshot(publishing(&bob, body)),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert!(!read.load(Ordering::SeqCst));
    // It reads as the refusal of a publication naming a repository that is not there.
    let refusal: Value =
        serde_json::from_slice(&to_bytes(refused.into_body(), 1 << 16).await.unwrap()).unwrap();
    let nowhere = api
        .put(
            "/v1/npm/acme/@acme%2fother",
            &bob,
            json!({
                "_id": "@acme/other",
                "name": "@acme/other",
                "versions": {
                    "1.0.0": {
                        "name": "@acme/other",
                        "version": "1.0.0",
                        "repository": "https://codehub.test/acme/nowhere",
                        "dist": { "integrity": integrity(b"tarball") },
                    },
                },
                "_attachments": {
                    "@acme/other-1.0.0.tgz": { "data": STANDARD.encode(b"tarball") },
                },
            }),
        )
        .await;
    assert_eq!(nowhere.status, StatusCode::FORBIDDEN);
    assert_eq!(refusal["error"], nowhere.body["error"]);
}
