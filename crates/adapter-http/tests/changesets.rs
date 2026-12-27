//! The routes that read a repository's changesets for the web screens, over the in-memory
//! adapters: one changeset, a page of history, a folder and a changeset's difference, and the
//! author and time a path's history now answers.

#[cfg(test)]
pub mod common;

use axum::http::StatusCode;
use common::Api;
use serde_json::{Value, json};

const PROBLEM: &str = "application/problem+json";

/// The repository `acme/app`, owned by `ada`, after two landings, and the two changesets.
#[cfg(test)]
async fn two_landings(api: &Api, ada: &str) -> (String, String) {
    api.repository(ada, "acme").await;
    api.stage(ada, "acme", "first", "README", "hello\n").await;
    api.stage(ada, "acme", "first", "src/a.txt", "one\n").await;
    let first = api.land(ada, "acme", "first").await.body["changeset"]
        .as_str()
        .unwrap()
        .to_owned();
    api.stage(ada, "acme", "second", "src/a.txt", "two\n").await;
    let second = api.land(ada, "acme", "second").await.body["changeset"]
        .as_str()
        .unwrap()
        .to_owned();
    (first, second)
}

#[tokio::test]
async fn answers_a_changeset_with_its_parents_author_time_message_and_checks() {
    let api = Api::new();
    let ada = api.token("ada");
    let (first, second) = two_landings(&api, &ada).await;

    let reply = api
        .get(
            &format!("/v1/orgs/acme/repos/app/changesets/{second}"),
            &ada,
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        reply.body,
        json!({
            "id": second,
            "parents": [first],
            "author": "https://id.test ada",
            "actor": null,
            "timestamp": reply.body["timestamp"],
            "message": "land",
            "checks": {"state": "none", "reverted": false},
        })
    );
    assert!(reply.body["timestamp"].is_i64());

    let unknown = api
        .get(
            &format!(
                "/v1/orgs/acme/repos/app/changesets/{}",
                app::domain::store::address::Address::of(b"nothing")
            ),
            &ada,
        )
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(unknown.content_type, PROBLEM);
    let malformed = api
        .get("/v1/orgs/acme/repos/app/changesets/nonsense", &ada)
        .await;
    assert_eq!(malformed.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn lists_changesets_newest_first_a_page_at_a_time() {
    let api = Api::new();
    let ada = api.token("ada");
    let (first, second) = two_landings(&api, &ada).await;

    let page = api
        .get("/v1/orgs/acme/repos/app/changesets?limit=1", &ada)
        .await;
    assert_eq!(page.status, StatusCode::OK);
    let ids = |reply: &Value| -> Vec<String> {
        reply["changesets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|changeset| changeset["id"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(ids(&page.body), [second.as_str()]);
    assert_eq!(page.body["changesets"][0]["checks"]["state"], "none");
    assert_eq!(page.body["next"], first);
    let rest = api
        .get(
            &format!("/v1/orgs/acme/repos/app/changesets?limit=1&cursor={first}"),
            &ada,
        )
        .await;
    assert_eq!(ids(&rest.body), [first.as_str()]);
    assert_eq!(rest.body["next"], Value::Null);

    let readme = api
        .get("/v1/orgs/acme/repos/app/changesets?path=README", &ada)
        .await;
    assert_eq!(ids(&readme.body), [first.as_str()]);
    let at_first = api
        .get(
            &format!("/v1/orgs/acme/repos/app/changesets?at={first}"),
            &ada,
        )
        .await;
    assert_eq!(ids(&at_first.body), [first]);

    for limit in ["0", "101"] {
        let refused = api
            .get(
                &format!("/v1/orgs/acme/repos/app/changesets?limit={limit}"),
                &ada,
            )
            .await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{limit}");
    }
    let nothing = app::domain::store::address::Address::of(b"nothing");
    let foreign = api
        .get(
            &format!("/v1/orgs/acme/repos/app/changesets?cursor={nothing}"),
            &ada,
        )
        .await;
    assert_eq!(foreign.status, StatusCode::BAD_REQUEST);
    assert_eq!(foreign.content_type, PROBLEM);
    let unknown_at = api
        .get(
            &format!("/v1/orgs/acme/repos/app/changesets?at={nothing}"),
            &ada,
        )
        .await;
    assert_eq!(unknown_at.status, StatusCode::NOT_FOUND);
    // The control: the largest page is taken.
    let largest = api
        .get("/v1/orgs/acme/repos/app/changesets?limit=100", &ada)
        .await;
    assert_eq!(largest.status, StatusCode::OK);
}

#[tokio::test]
async fn lists_a_folder_with_the_changeset_that_last_changed_each_entry() {
    let api = Api::new();
    let ada = api.token("ada");
    let (first, second) = two_landings(&api, &ada).await;

    let root = api
        .get(
            &format!("/v1/orgs/acme/repos/app/changesets/{second}/tree"),
            &ada,
        )
        .await;
    assert_eq!(root.status, StatusCode::OK);
    assert_eq!(root.body["entries"][0]["name"], "README");
    assert_eq!(root.body["entries"][0]["kind"], "regular");
    assert_eq!(root.body["entries"][0]["last"]["id"], first);
    assert_eq!(root.body["entries"][1]["name"], "src");
    assert_eq!(root.body["entries"][1]["kind"], "folder");
    assert_eq!(
        root.body["entries"][1]["last"],
        json!({
            "id": second,
            "author": "https://id.test ada",
            "actor": null,
            "timestamp": root.body["entries"][1]["last"]["timestamp"],
            "message": "land",
        })
    );
    let src = api
        .get(
            &format!("/v1/orgs/acme/repos/app/changesets/{second}/tree?path=src"),
            &ada,
        )
        .await;
    assert_eq!(src.body["entries"].as_array().unwrap().len(), 1);
    let none = api
        .get(
            &format!("/v1/orgs/acme/repos/app/changesets/{second}/tree?path=README"),
            &ada,
        )
        .await;
    assert_eq!(none.status, StatusCode::OK);
    assert_eq!(none.body, json!({"entries": []}));
}

#[tokio::test]
async fn answers_a_changesets_difference_with_its_line_counts() {
    let api = Api::new();
    let ada = api.token("ada");
    let (first, second) = two_landings(&api, &ada).await;

    let diff = api
        .get(
            &format!("/v1/orgs/acme/repos/app/changesets/{second}/diff"),
            &ada,
        )
        .await;
    assert_eq!(diff.status, StatusCode::OK);
    assert_eq!(
        diff.body,
        json!({
            "base": first,
            "diffs": [{
                "path": "src/a.txt",
                "status": "modified",
                "diff": {
                    "type": "lines",
                    "unified": "--- a/src/a.txt\n+++ b/src/a.txt\n@@ -1,1 +1,1 @@\n-one\n+two\n",
                },
                "added": 1,
                "removed": 1,
            }],
        })
    );
    let from_nothing = api
        .get(
            &format!("/v1/orgs/acme/repos/app/changesets/{first}/diff?path=README"),
            &ada,
        )
        .await;
    assert_eq!(from_nothing.body["base"], Value::Null);
    assert_eq!(from_nothing.body["diffs"][0]["status"], "added");
    assert_eq!(from_nothing.body["diffs"].as_array().unwrap().len(), 1);
    let against = api
        .get(
            &format!("/v1/orgs/acme/repos/app/changesets/{second}/diff?base={second}"),
            &ada,
        )
        .await;
    assert_eq!(against.body, json!({"base": second, "diffs": []}));
}

#[tokio::test]
async fn a_path_history_answers_each_versions_author_and_time() {
    let api = Api::new();
    let ada = api.token("ada");
    let (_, second) = two_landings(&api, &ada).await;

    let history = api
        .get("/v1/orgs/acme/repos/app/history/src/a.txt", &ada)
        .await;
    assert_eq!(history.status, StatusCode::OK);
    let newest = &history.body["versions"][0];
    assert_eq!(newest["changeset"], second);
    assert_eq!(newest["author"], "https://id.test ada");
    assert!(newest["timestamp"].is_i64());
    assert_eq!(newest["message"], "land");
}

#[tokio::test]
async fn reads_a_file_as_of_the_changeset_at_names() {
    let api = Api::new();
    let ada = api.token("ada");
    let (first, _) = two_landings(&api, &ada).await;
    let read = |query: String| {
        let (api, ada) = (&api, &ada);
        async move {
            api.get(
                &format!("/v1/orgs/acme/repos/app/files/src/a.txt{query}"),
                ada,
            )
            .await
        }
    };

    let old = read(format!("?at={first}")).await;
    assert_eq!(old.status, StatusCode::OK);
    assert_eq!(api.download("acme", &old.body["download"]).await, "one\n");
    let main = read(String::new()).await;
    assert_eq!(api.download("acme", &main.body["download"]).await, "two\n");

    let nothing = app::domain::store::address::Address::of(b"nothing");
    let unknown = read(format!("?at={nothing}")).await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(unknown.content_type, PROBLEM);
    // As `history` and the list of changesets answer it.
    for route in ["history/src/a.txt", "changesets"] {
        let other = api
            .get(
                &format!("/v1/orgs/acme/repos/app/{route}?at={nothing}"),
                &ada,
            )
            .await;
        assert_eq!(
            (other.status, other.body),
            (unknown.status, unknown.body.clone())
        );
    }
    let malformed = read("?at=nonsense".to_owned()).await;
    assert_eq!(malformed.status, StatusCode::BAD_REQUEST);
    assert_eq!(malformed.content_type, PROBLEM);
}
