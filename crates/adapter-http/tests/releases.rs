//! The routes of the refs and the release refs.

#[cfg(test)]
pub mod common;

use app::port::driven::source::changeset_log::{ChangesetLog, Ref};
use axum::http::{Method, StatusCode};
use common::Api;
use serde_json::json;
use test_support::contract::Deployment;

#[cfg(test)]
const REFS: &str = "/v1/orgs/acme/repos/app/refs";

/// A repository of `ada` with one changeset on `main` that is also `last-green`.
#[cfg(test)]
async fn green(api: &Api, ada: &str) -> String {
    api.repository(ada, "acme").await;
    api.stage(ada, "acme", "d", "a.txt", "one\n").await;
    let landed = api.land(ada, "acme", "d").await;
    let changeset = landed.body["changeset"].as_str().unwrap().to_owned();
    let repository = api.repository_id("acme").await;
    let log = api.stores.log();
    let held = log.read_ref(repository, Ref::LastGreen).await.unwrap();
    log.compare_and_swap(repository, Ref::LastGreen, held, changeset.parse().unwrap())
        .await
        .unwrap();
    changeset
}

#[tokio::test]
async fn creates_lists_and_deletes_a_release_ref() {
    let api = Api::new();
    let ada = api.token("ada");
    let changeset = green(&api, &ada).await;
    let uri = format!("{REFS}/release/app/v1");

    let created = api.put(&uri, &ada, json!({"target": changeset})).await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    assert_eq!(
        created.body,
        json!({"name": "release/app/v1", "changeset": changeset})
    );
    let listed = api.get(REFS, &ada).await;
    assert_eq!(
        listed.body,
        json!({"refs": [
            {"name": "main", "changeset": changeset},
            {"name": "last-green", "changeset": changeset},
            {"name": "release/app/v1", "changeset": changeset},
        ]})
    );

    let deleted = api
        .send(
            Method::DELETE,
            &format!("{uri}?expected={changeset}"),
            Some(&ada),
            None,
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
}

#[tokio::test]
async fn answers_each_refusal_with_its_status() {
    let api = Api::new();
    let ada = api.token("ada");
    let changeset = green(&api, &ada).await;
    let uri = format!("{REFS}/release/v1");
    api.put(&uri, &ada, json!({"target": changeset})).await;

    let exists = api.put(&uri, &ada, json!({"target": changeset})).await;
    assert_eq!(exists.status, StatusCode::CONFLICT);
    let bad_name = api
        .put(
            &format!("{REFS}/release/a%20b"),
            &ada,
            json!({"target": changeset}),
        )
        .await;
    assert_eq!(bad_name.status, StatusCode::BAD_REQUEST);
    let folder_on_move = api
        .put(
            &uri,
            &ada,
            json!({"target": changeset, "expected": changeset, "folder": "src"}),
        )
        .await;
    assert_eq!(folder_on_move.status, StatusCode::BAD_REQUEST);
    let missing = api
        .send(
            Method::DELETE,
            &format!("{REFS}/release/none?expected={changeset}"),
            Some(&ada),
            None,
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}
