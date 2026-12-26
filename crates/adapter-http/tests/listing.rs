//! The routes that list organisations and repositories, and that describe a repository.

#[cfg(test)]
pub mod common;

use app::use_case::organisation::administration::Administration;
use axum::http::{Method, StatusCode};
use common::{Api, router, send};
use serde_json::{Value, json};

#[tokio::test]
async fn lists_repositories_with_overview_and_main_a_page_at_a_time_by_an_opaque_cursor() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    api.stage(&ada, "acme", "d", "a.txt", "one\n").await;
    let landed = api.land(&ada, "acme", "d").await;
    let created = api
        .post(
            "/v1/orgs/acme/repos",
            &ada,
            json!({"name": "docs", "description": "The docs."}),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED);

    let first = api.get("/v1/orgs/acme/repos?limit=1", &ada).await;

    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    let app = api.repository_id("acme").await;
    assert_eq!(
        first.body["repos"],
        json!([{
            "name": "app",
            "id": app.value(),
            "description": "",
            "public": false,
            "main": landed.body["changeset"],
        }])
    );
    let cursor = first.body["next"].as_str().unwrap();
    assert_ne!(cursor, "app");
    let second = api
        .get(
            &format!("/v1/orgs/acme/repos?limit=1&cursor={cursor}"),
            &ada,
        )
        .await;
    assert_eq!(second.status, StatusCode::OK, "{}", second.body);
    assert_eq!(second.body["repos"][0]["name"], "docs");
    assert_eq!(second.body["repos"][0]["description"], "The docs.");
    assert_eq!(second.body["repos"][0]["main"], Value::Null);
    assert_eq!(second.body["next"], Value::Null);
    let whole = api.get("/v1/orgs/acme/repos", &ada).await;
    assert_eq!(whole.body["repos"].as_array().unwrap().len(), 2);
    assert_eq!(whole.body["next"], Value::Null);
}

#[tokio::test]
async fn refuses_a_limit_outside_1_to_100_and_a_cursor_no_listing_gave() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;

    for refused in [
        "/v1/orgs/acme/repos?limit=0",
        "/v1/orgs/acme/repos?limit=101",
        "/v1/orgs/acme/repos?limit=many",
        "/v1/orgs/acme/repos?cursor=not!base64",
        "/v1/orgs/acme/repos?cursor=QXBw",
        "/v1/orgs?limit=0",
        "/v1/orgs?cursor=not!base64",
    ] {
        let reply = api.get(refused, &ada).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{refused}");
    }
    // The control: the bounds themselves and a cursor of a name are taken.
    for taken in [
        "/v1/orgs/acme/repos?limit=1",
        "/v1/orgs/acme/repos?limit=100",
        "/v1/orgs/acme/repos?cursor=YXBw",
        "/v1/orgs?limit=100",
    ] {
        let reply = api.get(taken, &ada).await;
        assert_eq!(reply.status, StatusCode::OK, "{taken}: {}", reply.body);
    }
}

#[tokio::test]
async fn lists_the_organisations_the_caller_belongs_to() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;
    api.repository(&ada, "beta").await;

    let listed = api.get("/v1/orgs?limit=1", &ada).await;
    let cursor = listed.body["next"].as_str().unwrap().to_owned();
    let rest = api
        .get(&format!("/v1/orgs?limit=1&cursor={cursor}"), &ada)
        .await;
    let none = api.get("/v1/orgs", &bob).await;

    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(listed.body["orgs"], json!([{"name": "acme"}]));
    assert_eq!(rest.body, json!({"orgs": [{"name": "beta"}], "next": null}));
    assert_eq!(none.body, json!({"orgs": [], "next": null}));
    let unauthenticated = api.send(Method::GET, "/v1/orgs", None, None).await;
    assert_eq!(unauthenticated.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn describes_a_repository_and_refuses_a_description_that_is_not_one_line_of_350() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let uri = "/v1/orgs/acme/repos/app";

    let described = api
        .send(
            Method::PATCH,
            uri,
            Some(&ada),
            Some(json!({"description": "가".repeat(350)})),
        )
        .await;

    assert_eq!(described.status, StatusCode::OK, "{}", described.body);
    assert_eq!(described.body["description"], "가".repeat(350));
    assert_eq!(described.body["public"], false);
    for refused in [
        json!({"description": "two\nlines"}),
        json!({"description": "a\u{7}bell"}),
        json!({"description": "가".repeat(351)}),
        json!({}),
    ] {
        let reply = api
            .send(Method::PATCH, uri, Some(&ada), Some(refused.clone()))
            .await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{refused}");
    }
    let refused = api
        .post(
            "/v1/orgs/acme/repos",
            &ada,
            json!({"name": "docs", "description": "two\nlines"}),
        )
        .await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    let shown = api.get(uri, &ada).await;
    assert_eq!(shown.body["description"], "가".repeat(350));
    assert_eq!(
        api.get("/v1/orgs/acme/repos/docs", &ada).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn answers_404_to_describing_a_repository_the_caller_cannot_read_and_403_to_a_reader() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;
    let uri = "/v1/orgs/acme/repos/app";
    let change = json!({"description": "bob's"});

    let unread = api
        .send(Method::PATCH, uri, Some(&bob), Some(change.clone()))
        .await;
    let principal = api.principal_id("bob").await;
    let member = json!({"principal": principal, "role": "member"});
    let added = api.put("/v1/orgs/acme/members", &ada, member).await;
    assert!(added.status.is_success(), "{}", added.body);
    let grant = json!({"principal": principal, "prefix": "", "access": "read"});
    let granted = api.put("/v1/orgs/acme/repos/app/grants", &ada, grant).await;
    assert!(granted.status.is_success(), "{}", granted.body);
    let read = api.send(Method::PATCH, uri, Some(&bob), Some(change)).await;

    assert_eq!(unread.status, StatusCode::NOT_FOUND);
    assert_eq!(read.status, StatusCode::FORBIDDEN);
    assert_eq!(api.get(uri, &bob).await.body["description"], "");
}

#[tokio::test]
async fn answers_null_for_public_where_an_outside_decision_point_decides() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let external = router(&api.stores, Administration::External);

    let overview = send(
        external.clone(),
        Method::GET,
        "/v1/orgs/acme/repos/app",
        Some(&ada),
        None,
    )
    .await;
    let listed = send(
        external,
        Method::GET,
        "/v1/orgs/acme/repos",
        Some(&ada),
        None,
    )
    .await;

    assert_eq!(overview.status, StatusCode::OK, "{}", overview.body);
    assert_eq!(overview.body["public"], Value::Null);
    assert!(overview.body.as_object().unwrap().contains_key("public"));
    assert_eq!(listed.body["repos"][0]["public"], Value::Null);
    // The control: codehub's own members say it is private.
    assert_eq!(
        api.get("/v1/orgs/acme/repos/app", &ada).await.body["public"],
        false
    );
}
