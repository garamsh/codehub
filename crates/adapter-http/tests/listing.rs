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
        json!({"description": null}),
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

/// Asserts that `value` is what `schema` of `document` admits, for the keywords the listing's
/// schemas use. `pattern` is not checked, and any other keyword it does not know fails.
#[cfg(test)]
fn assert_admits(document: &Value, schema: &Value, value: &Value, at: &str) {
    for (keyword, rule) in schema.as_object().unwrap() {
        match keyword.as_str() {
            "description" => {}
            "$ref" => {
                let named = rule.as_str().unwrap().strip_prefix('#').unwrap();
                assert_admits(document, document.pointer(named).unwrap(), value, at);
            }
            "allOf" => {
                for part in rule.as_array().unwrap() {
                    assert_admits(document, part, value, at);
                }
            }
            "type" => {
                let is = |name: &str| match name {
                    "object" => value.is_object(),
                    "array" => value.is_array(),
                    "string" => value.is_string(),
                    "integer" => value.is_u64() || value.is_i64(),
                    "boolean" => value.is_boolean(),
                    "null" => value.is_null(),
                    other => panic!("unknown type {other}"),
                };
                let admitted = match rule.as_array() {
                    Some(names) => names.iter().any(|name| is(name.as_str().unwrap())),
                    None => is(rule.as_str().unwrap()),
                };
                assert!(admitted, "{at}: {value} is not {rule}");
            }
            "required" => {
                for name in rule.as_array().unwrap() {
                    let name = name.as_str().unwrap();
                    assert!(value.get(name).is_some(), "{at}: no {name} in {value}");
                }
            }
            "properties" => {
                for (name, property) in rule.as_object().unwrap() {
                    if let Some(member) = value.get(name) {
                        assert_admits(document, property, member, &format!("{at}.{name}"));
                    }
                }
            }
            "items" => {
                for item in value.as_array().into_iter().flatten() {
                    assert_admits(document, rule, item, &format!("{at}[]"));
                }
            }
            "maxLength" => {
                if let Some(text) = value.as_str() {
                    let most = usize::try_from(rule.as_u64().unwrap()).unwrap();
                    assert!(text.chars().count() <= most, "{at}: too long");
                }
            }
            "minimum" => {
                if let Some(number) = value.as_i64() {
                    assert!(number >= rule.as_i64().unwrap(), "{at}: {number}");
                }
            }
            "pattern" => {}
            other => panic!("{at}: a keyword this does not check: {other}"),
        }
    }
}

#[tokio::test]
async fn sends_and_takes_the_bodies_the_openapi_document_describes() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let document: Value = serde_json::from_str(api_spec::OPENAPI).unwrap();
    let body = |path: &str, method: &str, part: &str| {
        let pointer = format!(
            "/paths/{}/{method}/{part}/content/application~1json/schema",
            path.replace('/', "~1")
        );
        document.pointer(&pointer).unwrap().clone()
    };
    let listing = "/v1/orgs/{org}/repos";
    let one = "/v1/orgs/{org}/repos/{repo}";
    let new = json!({"name": "docs", "description": "The docs."});
    let change = json!({"description": "Changed."});

    assert_admits(
        &document,
        &body(listing, "post", "requestBody"),
        &new,
        "POST",
    );
    let created = api.post("/v1/orgs/acme/repos", &ada, new).await;
    assert_admits(
        &document,
        &body(one, "patch", "requestBody"),
        &change,
        "PATCH",
    );
    let described = api
        .send(
            Method::PATCH,
            "/v1/orgs/acme/repos/docs",
            Some(&ada),
            Some(change),
        )
        .await;
    let shown = api.get("/v1/orgs/acme/repos/docs", &ada).await;
    let listed = api.get("/v1/orgs/acme/repos", &ada).await;
    let organisations = api.get("/v1/orgs", &ada).await;

    assert_eq!(created.status, StatusCode::CREATED);
    for (reply, path, method) in [
        (&described, one, "patch"),
        (&shown, one, "get"),
        (&listed, listing, "get"),
        (&organisations, "/v1/orgs", "get"),
    ] {
        assert_eq!(
            reply.status,
            StatusCode::OK,
            "{method} {path}: {}",
            reply.body
        );
        let schema = body(path, method, "responses/200");
        assert_admits(&document, &schema, &reply.body, &format!("{method} {path}"));
    }
}

#[tokio::test]
async fn answers_the_same_for_a_repository_it_cannot_read_a_deleted_one_and_a_missing_one() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;
    let created = api
        .post("/v1/orgs/acme/repos", &ada, json!({"name": "gone"}))
        .await;
    assert_eq!(created.status, StatusCode::CREATED);
    let deleted = api
        .send(Method::DELETE, "/v1/orgs/acme/repos/gone", Some(&ada), None)
        .await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    // `app` is there and bob reads nothing of it, `gone` is deleted and `none` never was.
    for (method, suffix, body) in [
        (Method::PATCH, "", Some(json!({"description": "bob's"}))),
        (Method::DELETE, "", None),
        (Method::POST, "/undelete", None),
        (Method::GET, "", None),
    ] {
        let mut answers = Vec::new();
        for name in ["app", "gone", "none"] {
            let reply = api
                .send(
                    method.clone(),
                    &format!("/v1/orgs/acme/repos/{name}{suffix}"),
                    Some(&bob),
                    body.clone(),
                )
                .await;
            let named = reply.body.to_string().replace(&format!("acme/{name}"), "?");
            answers.push((reply.status, named));
        }
        assert_eq!(answers[0].0, StatusCode::NOT_FOUND, "{method}{suffix}");
        assert_eq!(answers[0], answers[1], "{method}{suffix}");
        assert_eq!(answers[0], answers[2], "{method}{suffix}");
    }
}
