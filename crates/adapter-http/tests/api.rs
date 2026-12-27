//! The HTTP API over the in-memory adapters, through requests to the router.

#[cfg(test)]
pub mod common;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use adapter_http::{AcceptRate, Limits};
use adapter_memory::MemoryIdentityTokenIssuance;
use app::domain::organisation::actor::{Act, ActEntry};
use app::domain::organisation::delegation::{Delegation, Scope};
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::organisation::principal::PrincipalId;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::upload::UploadId;
use app::port::driven::organisation::identity_verification::Verified;
use app::port::driven::organisation::repository_directory::DirectoryError;
use app::port::driving::organisation::repositories::{Repositories, RepositoriesError};
use app::use_case::organisation::administration::Administration;
use axum::http::{Method, StatusCode};
use common::{Api, HOLD, Reply, router, router_limited, router_ready, router_with, send, state};
use serde_json::{Value, json};
use std::num::NonZeroU32;

const PROBLEM: &str = "application/problem+json";

#[cfg(test)]
fn address(content: &str) -> String {
    Address::of(content.as_bytes()).to_string()
}

#[tokio::test]
async fn refuses_a_request_without_a_valid_token() {
    let api = Api::new();
    let ada = api.token("ada");
    let create = |token: Option<String>| {
        let api = &api;
        async move {
            api.send(
                Method::POST,
                "/v1/orgs",
                token.as_deref(),
                Some(json!({"name": "acme"})),
            )
            .await
        }
    };
    for token in [None, Some("unknown".to_owned())] {
        let reply = create(token).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
        assert_eq!(reply.content_type, PROBLEM);
        assert_eq!(reply.body["status"], 401);
    }
    // An empty token and a scheme other than bearer are refused alike.
    for header in ["Bearer ", "Basic abc", "Bearer"] {
        let request = axum::http::Request::builder()
            .method(Method::POST)
            .uri("/v1/orgs")
            .header(axum::http::header::AUTHORIZATION, header)
            .body(axum::body::Body::from(json!({"name": "acme"}).to_string()))
            .unwrap();
        let response = tower::ServiceExt::oneshot(router_for(&api), request)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{header}");
    }
    // The same request with a valid token is served, so the refusals were the token's.
    assert_eq!(create(Some(ada)).await.status, StatusCode::CREATED);
}

#[cfg(test)]
fn router_for(api: &Api) -> axum::Router {
    router(&api.stores, Administration::BuiltIn)
}

#[tokio::test]
async fn stages_lands_reads_and_lists_the_history_of_a_file() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;

    api.stage(&ada, "acme", "first", "src/a.txt", "one\n").await;
    let landed = api.land(&ada, "acme", "first").await;
    assert_eq!(landed.status, StatusCode::OK);
    let first: Address = landed.body["changeset"].as_str().unwrap().parse().unwrap();

    api.stage(&ada, "acme", "second", "src/a.txt", "two\n")
        .await;
    let landed = api.land(&ada, "acme", "second").await;
    assert_eq!(landed.status, StatusCode::OK);
    let second = landed.body["changeset"].as_str().unwrap().to_owned();
    assert_ne!(first.to_string(), second);

    let file = api
        .get("/v1/orgs/acme/repos/app/files/src/a.txt", &ada)
        .await;
    assert_eq!(file.status, StatusCode::OK);
    assert_eq!(file.body["kind"], "regular");
    assert_eq!(api.download("acme", &file.body["download"]).await, "two\n");

    let history = api
        .get("/v1/orgs/acme/repos/app/history/src/a.txt", &ada)
        .await;
    assert_eq!(history.status, StatusCode::OK);
    let versions = history.body["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0]["changeset"], second);
    assert_eq!(versions[0]["content"], address("two\n"));
    assert_eq!(versions[1]["changeset"], first.to_string());
    assert_eq!(versions[1]["content"], address("one\n"));
    assert_eq!(versions[1]["path"], "src/a.txt");

    // As of the first changeset, the history is its one version.
    let earlier = api
        .get(
            &format!("/v1/orgs/acme/repos/app/history/src/a.txt?at={first}"),
            &ada,
        )
        .await;
    assert_eq!(earlier.body["versions"].as_array().unwrap().len(), 1);

    // A staged deletion lands, and the file is gone.
    let deleted = api
        .send(
            Method::DELETE,
            "/v1/orgs/acme/repos/app/drafts/gone/files/src/a.txt",
            Some(&ada),
            None,
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    assert_eq!(api.land(&ada, "acme", "gone").await.status, StatusCode::OK);
    let file = api
        .get("/v1/orgs/acme/repos/app/files/src/a.txt", &ada)
        .await;
    assert_eq!(file.status, StatusCode::NOT_FOUND);
    assert_eq!(file.content_type, PROBLEM);
}

/// A landing answers its position, its change's version and its attempt; asked again with the
/// attempt it answers the same, and another workspace is refused that attempt.
#[tokio::test]
async fn answers_a_landing_asked_again_with_its_attempt() {
    const ATTEMPT: &str = "01890a5d-ac96-774b-bcce-b302099a8057";
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    api.stage(&ada, "acme", "x", "a.txt", "one\n").await;
    api.stage(&ada, "acme", "y", "b.txt", "one\n").await;
    let land = async |draft: &str, attempt: &str| {
        let uri = format!("/v1/orgs/acme/repos/app/drafts/{draft}/land");
        let body = json!({"message": "land", "attempt": attempt});
        api.post(&uri, &ada, body).await
    };

    let landed = land("x", ATTEMPT).await;
    assert_eq!(landed.status, StatusCode::OK);
    assert_eq!(landed.body["position"], 1);
    assert_eq!(landed.body["version"], 1);
    assert!(landed.body["change"].is_u64());
    assert_eq!(landed.body["attempt"], ATTEMPT);
    let workspace = json!({"instance": 0, "version": 1});
    assert_eq!(landed.body["workspace"], workspace);
    let again = land("x", ATTEMPT).await;
    assert_eq!((again.status, again.body), (StatusCode::OK, landed.body));

    let reused = land("y", ATTEMPT).await;
    assert_eq!(reused.status, StatusCode::CONFLICT);
    assert_eq!(reused.body.get("answer"), None);
    let malformed = land("y", "1").await;
    assert_eq!(malformed.status, StatusCode::BAD_REQUEST);
    // The control: without an attempt the server makes one.
    let own = api.land(&ada, "acme", "y").await;
    assert_eq!(
        (own.status, own.body["position"].as_u64()),
        (StatusCode::OK, Some(2))
    );
    assert_ne!(own.body["attempt"], ATTEMPT);
}

#[tokio::test]
async fn names_the_path_of_a_conflicting_landing() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    api.stage(&ada, "acme", "base", "a.txt", "one\n").await;
    assert_eq!(api.land(&ada, "acme", "base").await.status, StatusCode::OK);

    // Both drafts start from the same `main`; one edits a.txt, the other a.txt and b.txt.
    api.stage(&ada, "acme", "x", "a.txt", "two\n").await;
    api.stage(&ada, "acme", "y", "a.txt", "three\n").await;
    api.stage(&ada, "acme", "y", "b.txt", "other\n").await;
    assert_eq!(api.land(&ada, "acme", "x").await.status, StatusCode::OK);

    let conflict = api.land(&ada, "acme", "y").await;
    assert_eq!(conflict.status, StatusCode::CONFLICT);
    assert_eq!(conflict.content_type, PROBLEM);
    // Only the conflicting path is named, not every path of the draft.
    assert_eq!(conflict.body["paths"], json!(["a.txt"]));
    assert_eq!(conflict.body["answer"], "conflict");

    // The control: a draft on a path `main` did not change lands.
    api.stage(&ada, "acme", "z", "c.txt", "fresh\n").await;
    assert_eq!(api.land(&ada, "acme", "z").await.status, StatusCode::OK);
}

#[cfg(test)]
async fn add_member(api: &Api, admin: &str, org: &str, name: &str, role: &str) -> StatusCode {
    api.put(
        &format!("/v1/orgs/{org}/members"),
        admin,
        json!({"principal": api.principal_id(name).await, "role": role}),
    )
    .await
    .status
}

#[cfg(test)]
async fn delete(api: &Api, token: &str, uri: &str) -> Reply {
    api.send(Method::DELETE, uri, Some(token), None).await
}

#[cfg(test)]
async fn grant(api: &Api, method: Method, admin: &str, name: &str, prefix: &str) -> StatusCode {
    let path = "/v1/orgs/acme/repos/app/grants";
    if method == Method::DELETE {
        let id = api.principal_id(name).await;
        let query = format!("principal={id}&prefix={prefix}&access=write");
        return delete(api, admin, &format!("{path}?{query}")).await.status;
    }
    api.send(
        method,
        path,
        Some(admin),
        Some(json!({
            "principal": api.principal_id(name).await,
            "prefix": prefix,
            "access": "write",
        })),
    )
    .await
    .status
}

#[tokio::test]
async fn refuses_a_run_grant_with_a_prefix_and_gives_one_for_the_whole_repository() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    add_member(&api, &ada, "acme", "bob", "member").await;
    let run_grant = |prefix: &'static str| {
        let (api, ada) = (&api, &ada);
        async move {
            api.send(
                Method::PUT,
                "/v1/orgs/acme/repos/app/grants",
                Some(ada),
                Some(json!({
                    "principal": api.principal_id("bob").await,
                    "prefix": prefix,
                    "access": "run",
                })),
            )
            .await
        }
    };

    let refused = run_grant("src").await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert_eq!(refused.content_type, PROBLEM);
    // The control: the same grant for the whole repository is given.
    assert_eq!(run_grant("").await.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn refuses_an_image_grant_with_a_prefix_and_gives_one_for_the_whole_repository() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    add_member(&api, &ada, "acme", "bob", "member").await;
    let image_grant = |access: &'static str, prefix: &'static str| {
        let (api, ada) = (&api, &ada);
        async move {
            api.send(
                Method::PUT,
                "/v1/orgs/acme/repos/app/grants",
                Some(ada),
                Some(json!({
                    "principal": api.principal_id("bob").await,
                    "prefix": prefix,
                    "access": access,
                })),
            )
            .await
        }
    };

    for access in ["image_pull", "image_push"] {
        let refused = image_grant(access, "src").await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST);
        assert_eq!(refused.content_type, PROBLEM);
        // The control: the same grant for the whole repository is given.
        assert_eq!(image_grant(access, "").await.status, StatusCode::NO_CONTENT);
    }
}

#[tokio::test]
async fn names_the_paths_of_a_landing_the_caller_may_not_write() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;
    assert_eq!(
        add_member(&api, &ada, "acme", "bob", "member").await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        grant(&api, Method::PUT, &ada, "bob", "").await,
        StatusCode::NO_CONTENT
    );

    // bob stages under docs and src while he may write everywhere, then loses docs.
    api.stage(&bob, "acme", "work", "docs/x.txt", "x\n").await;
    api.stage(&bob, "acme", "work", "src/y.txt", "y\n").await;
    api.stage(&bob, "acme", "safe", "src/z.txt", "z\n").await;
    assert_eq!(
        grant(&api, Method::DELETE, &ada, "bob", "").await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        grant(&api, Method::PUT, &ada, "bob", "src").await,
        StatusCode::NO_CONTENT
    );

    let denied = api.land(&bob, "acme", "work").await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN);
    assert_eq!(denied.content_type, PROBLEM);
    assert_eq!(denied.body["paths"], json!(["docs/x.txt"]));

    // The control: a draft inside what he may still write lands.
    assert_eq!(api.land(&bob, "acme", "safe").await.status, StatusCode::OK);
}

#[tokio::test]
async fn names_the_path_a_caller_may_not_stage() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;
    add_member(&api, &ada, "acme", "bob", "member").await;
    grant(&api, Method::PUT, &ada, "bob", "src").await;

    let content = api.upload(&bob, "acme", "work", "x\n").await;
    let stage = |path: &'static str| {
        let (api, bob, content) = (&api, &bob, &content);
        async move {
            api.put(
                &format!("/v1/orgs/acme/repos/app/drafts/work/files/{path}"),
                bob,
                json!({"kind": "regular", "content": content}),
            )
            .await
        }
    };
    let denied = stage("docs/x.txt").await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN);
    assert_eq!(denied.body["paths"], json!(["docs/x.txt"]));
    assert_eq!(stage("src/x.txt").await.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn answers_404_alike_to_a_non_member_and_for_a_missing_repository() {
    let api = Api::new();
    let ada = api.token("ada");
    let carol = api.token("carol");
    api.repository(&ada, "acme").await;
    api.stage(&ada, "acme", "first", "a.txt", "one\n").await;
    api.land(&ada, "acme", "first").await;

    // The control: the admin reads what the non-member cannot.
    let read = api.get("/v1/orgs/acme/repos/app/files/a.txt", &ada).await;
    assert_eq!(read.status, StatusCode::OK);

    let hidden = api.get("/v1/orgs/acme/repos/app/files/a.txt", &carol).await;
    let missing = api
        .get("/v1/orgs/acme/repos/ghost/files/a.txt", &carol)
        .await;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND);
    assert_eq!(hidden.content_type, PROBLEM);
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(
        hidden.body["detail"]
            .as_str()
            .map(|d| d.replace("app", "ghost")),
        missing.body["detail"].as_str().map(str::to_owned),
        "a hidden repository reads as a missing one"
    );

    let uploads = api
        .post(
            "/v1/orgs/acme/repos/app/uploads",
            &carol,
            json!({"draft": "work", "contents": [{"address": address("x"), "size": 1}]}),
        )
        .await;
    assert_eq!(uploads.status, StatusCode::NOT_FOUND);
    let accepted = api
        .post(
            "/v1/orgs/acme/repos/app/uploads/accept",
            &carol,
            json!({"draft": "work", "uploads": ["00000000000000000000000000000000"]}),
        )
        .await;
    assert_eq!(accepted.status, StatusCode::NOT_FOUND);
}

/// A client older than this server asks for an upload without a draft, and would put its bytes at
/// the content's own key: it is refused with 400 and told to upgrade (issue #502).
#[tokio::test]
async fn tells_a_client_older_than_the_server_to_upgrade() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;

    let earlier = api
        .post(
            "/v1/orgs/acme/repos/app/uploads",
            &ada,
            json!({"address": Address::of(b"x\n").to_string(), "size": 2}),
        )
        .await;
    assert_eq!(earlier.status, StatusCode::BAD_REQUEST, "{}", earlier.body);
    assert!(
        earlier.body["detail"].as_str().unwrap().contains("upgrade"),
        "{}",
        earlier.body
    );
    // Its staging names content no acceptance holds for the draft, and is told the same.
    let staged = api
        .put(
            "/v1/orgs/acme/repos/app/drafts/work/files/a",
            &ada,
            json!({"kind": "regular", "content": Address::of(b"x\n").to_string()}),
        )
        .await;
    assert_eq!(staged.status, StatusCode::BAD_REQUEST, "{}", staged.body);
    assert!(
        staged.body["detail"].as_str().unwrap().contains("upgrade"),
        "{}",
        staged.body
    );

    // The control: the current body is granted.
    let current = api
        .post(
            "/v1/orgs/acme/repos/app/uploads",
            &ada,
            json!({"draft": "work", "contents": [{"address": Address::of(b"x\n").to_string(), "size": 2}]}),
        )
        .await;
    assert_eq!(current.status, StatusCode::OK, "{}", current.body);
}

/// An upload granted to one principal's draft is answered missing when another principal names it
/// with a draft of the same name, as an upload never granted is; and staging its content in that
/// draft is refused as content never uploaded (ADR 0113).
#[tokio::test]
async fn answers_another_principals_upload_as_one_never_granted() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;
    add_member(&api, &ada, "acme", "bob", "member").await;
    grant(&api, Method::PUT, &ada, "bob", "").await;
    let address = Address::of(b"ada's\n").to_string();
    let granted = api
        .post(
            "/v1/orgs/acme/repos/app/uploads",
            &ada,
            json!({"draft": "work", "contents": [{"address": address, "size": 6}]}),
        )
        .await;
    let upload: UploadId = granted.body["grants"][0]["upload"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let repository = api.repository_id("acme").await;
    api.stores
        .objects
        .arrive(repository, upload, b"ada's\n".to_vec());

    let accept = |token: &str, uploads: Value| {
        let (api, token) = (&api, token.to_owned());
        async move {
            api.post(
                "/v1/orgs/acme/repos/app/uploads/accept",
                &token,
                json!({"draft": "work", "uploads": uploads}),
            )
            .await
        }
    };
    let never = "0".repeat(32);
    let others = accept(&bob, json!([upload.to_string()])).await;
    let unknown = accept(&bob, json!([never])).await;
    assert_eq!(others.status, StatusCode::OK);
    assert_eq!(
        others.body,
        json!({"accepted": [], "missing": [upload.to_string()]})
    );
    assert_eq!(unknown.body, json!({"accepted": [], "missing": [never]}));
    let staged = api
        .put(
            "/v1/orgs/acme/repos/app/drafts/work/files/a",
            &bob,
            json!({"kind": "regular", "content": address}),
        )
        .await;
    assert_eq!(staged.status, StatusCode::BAD_REQUEST, "{}", staged.body);

    // The control: the upload is ada's, and accepted for her draft.
    let own = accept(&ada, json!([upload.to_string()])).await;
    assert_eq!(
        own.body,
        json!({"accepted": [upload.to_string()], "missing": []})
    );
}

#[tokio::test]
async fn rejects_a_malformed_name_path_address_or_body() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let content = api.upload(&ada, "acme", "d", "x\n").await;
    let staged = json!({"kind": "regular", "content": content});

    let org = api
        .post("/v1/orgs", &ada, json!({"name": "Bad_Name"}))
        .await;
    let repo = api
        .post("/v1/orgs/acme/repos", &ada, json!({"name": "-bad"}))
        .await;
    let path = api
        .put(
            "/v1/orgs/acme/repos/app/drafts/d/files/a//b",
            &ada,
            staged.clone(),
        )
        .await;
    let draft = api
        .put(
            "/v1/orgs/acme/repos/app/drafts/Bad/files/a.txt",
            &ada,
            staged,
        )
        .await;
    let digest = api
        .put(
            "/v1/orgs/acme/repos/app/drafts/d/files/a.txt",
            &ada,
            json!({"kind": "regular", "content": "sha256:xyz"}),
        )
        .await;
    let body = api.post("/v1/orgs", &ada, json!({"nom": "acme2"})).await;
    let at = api
        .get("/v1/orgs/acme/repos/app/history/a.txt?at=nonsense", &ada)
        .await;
    let org_in_path = api.get("/v1/orgs/Acme/repos/app/files/a.txt", &ada).await;
    for (what, reply) in [
        ("organisation name", org),
        ("repository name", repo),
        ("path", path),
        ("draft name", draft),
        ("address", digest),
        ("body", body),
        ("history address", at),
        ("organisation in a path", org_in_path),
    ] {
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{what}");
        assert_eq!(reply.content_type, PROBLEM, "{what}");
    }

    // The control: well-formed values of the same requests are served.
    let ok = api.post("/v1/orgs", &ada, json!({"name": "acme2"})).await;
    assert_eq!(ok.status, StatusCode::CREATED);
}

#[tokio::test]
async fn answers_the_identity_of_a_repository_it_creates_and_none_for_an_organisation() {
    let api = Api::new();
    let ada = api.token("ada");

    let organisation = api.post("/v1/orgs", &ada, json!({"name": "acme"})).await;
    let app = api
        .post("/v1/orgs/acme/repos", &ada, json!({"name": "app"}))
        .await;
    let lib = api
        .post("/v1/orgs/acme/repos", &ada, json!({"name": "lib"}))
        .await;

    assert_eq!(organisation.status, StatusCode::CREATED);
    assert_eq!(organisation.body, json!({"name": "acme"}));
    assert_eq!(app.status, StatusCode::CREATED);
    assert_eq!(app.body["name"], "app");
    let (app_id, lib_id) = (app.body["id"].as_u64(), lib.body["id"].as_u64());
    assert!(
        app_id.is_some() && lib_id.is_some(),
        "{:?} {:?}",
        app.body,
        lib.body
    );
    assert_ne!(app_id, lib_id);
}

#[tokio::test]
async fn answers_a_repositorys_identity_to_a_reader_and_404_to_others_as_for_a_missing_one() {
    let api = Api::new();
    let ada = api.token("ada");
    let carol = api.token("carol");
    api.post("/v1/orgs", &ada, json!({"name": "acme"})).await;
    let created = api
        .post("/v1/orgs/acme/repos", &ada, json!({"name": "app"}))
        .await;
    assert_eq!(created.status, StatusCode::CREATED);

    let found = api.get("/v1/orgs/acme/repos/app", &ada).await;
    assert_eq!(found.status, StatusCode::OK);
    assert_eq!(found.body["name"], created.body["name"]);
    assert_eq!(found.body["id"], created.body["id"]);

    let hidden = api.get("/v1/orgs/acme/repos/app", &carol).await;
    let missing = api.get("/v1/orgs/acme/repos/ghost", &carol).await;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND);
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(
        hidden.body["detail"]
            .as_str()
            .map(|d| d.replace("app", "ghost")),
        missing.body["detail"].as_str().map(str::to_owned),
        "a hidden repository reads as a missing one"
    );
}

/// The `detail` of a 404 for `/v1/orgs/acme/repos/{name}`, with the repository's name made
/// `ghost`, so a hidden repository's answer compares with a missing one's.
#[cfg(test)]
fn not_found_detail(reply: &Reply, name: &str) -> Option<String> {
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
    reply.body["detail"]
        .as_str()
        .map(|detail| detail.replace(name, "ghost"))
}

#[tokio::test]
async fn answers_a_repositorys_identity_to_a_member_who_may_read_part_of_it() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;
    add_member(&api, &ada, "acme", "bob", "member").await;
    let whole = api.get("/v1/orgs/acme/repos/app", &ada).await;
    let missing = api.get("/v1/orgs/acme/repos/ghost", &bob).await;
    // The control: a member granted nothing on the repository is answered as for a missing one.
    assert_eq!(
        not_found_detail(&api.get("/v1/orgs/acme/repos/app", &bob).await, "app"),
        not_found_detail(&missing, "ghost")
    );

    grant(&api, Method::PUT, &ada, "bob", "src").await;
    let found = api.get("/v1/orgs/acme/repos/app", &bob).await;

    assert_eq!(found.status, StatusCode::OK, "{}", found.body);
    assert_eq!(found.body, whole.body);
}

#[tokio::test]
async fn answers_a_deleted_repository_as_a_missing_one() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    assert_eq!(
        api.get("/v1/orgs/acme/repos/app", &ada).await.status,
        StatusCode::OK
    );

    let deleted = delete(&api, &ada, "/v1/orgs/acme/repos/app").await;
    assert!(deleted.status.is_success(), "{}", deleted.body);

    assert_eq!(
        not_found_detail(&api.get("/v1/orgs/acme/repos/app", &ada).await, "app"),
        not_found_detail(&api.get("/v1/orgs/acme/repos/ghost", &ada).await, "ghost")
    );
}

#[tokio::test]
async fn refuses_a_repositorys_identity_to_a_bot_not_delegated_repo_read() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let bot = |token: &str, scope: &str| {
        let act = Act::from_entries(
            "https://id.test",
            [ActEntry {
                issuer: None,
                subject: BOT,
            }],
            None,
            None,
        )
        .unwrap()
        .unwrap()
        .delegated(Delegation::new(Scope::parse(scope), u64::MAX));
        api.stores.identity.register_verified(
            &token.parse().unwrap(),
            Verified {
                identity: Api::identity("ada"),
                act: Some(act),
                binding: None,
            },
        );
        token.to_owned()
    };
    let writer = bot("token-bot-write", "codehub:repo.write");
    let reader = bot("token-bot-read", "codehub:repo.read");

    let refused = api.get("/v1/orgs/acme/repos/app", &writer).await;
    let missing = api.get("/v1/orgs/acme/repos/ghost", &writer).await;

    assert_eq!(
        not_found_detail(&refused, "app"),
        not_found_detail(&missing, "ghost")
    );
    // The control: the same owner's bot delegated `codehub:repo.read` is answered.
    let found = api.get("/v1/orgs/acme/repos/app", &reader).await;
    assert_eq!(found.status, StatusCode::OK, "{}", found.body);
    assert_eq!(
        found.body,
        api.get("/v1/orgs/acme/repos/app", &ada).await.body
    );
}

#[tokio::test]
async fn adds_and_removes_members_named_by_principal_id() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;
    api.stage(&ada, "acme", "first", "a.txt", "one\n").await;
    api.land(&ada, "acme", "first").await;
    let read = || api.get("/v1/orgs/acme/repos/app/files/a.txt", &bob);

    assert_eq!(read().await.status, StatusCode::NOT_FOUND);
    // A member who is not an admin cannot add members.
    assert_eq!(
        add_member(&api, &bob, "acme", "bob", "admin").await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        add_member(&api, &ada, "acme", "bob", "member").await,
        StatusCode::NO_CONTENT
    );
    grant(&api, Method::PUT, &ada, "bob", "").await;
    assert_eq!(read().await.status, StatusCode::OK);

    let remove = |name: &'static str| {
        let (api, ada) = (&api, &ada);
        async move {
            let id = api.principal_id(name).await;
            let uri = format!("/v1/orgs/acme/members?principal={id}");
            delete(api, ada, &uri).await
        }
    };
    assert_eq!(remove("bob").await.status, StatusCode::NO_CONTENT);
    assert_eq!(read().await.status, StatusCode::NOT_FOUND);
    // Removing someone who is not a member is not found.
    assert_eq!(remove("bob").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn rejects_a_removal_with_a_missing_or_malformed_query_parameter() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    add_member(&api, &ada, "acme", "bob", "member").await;
    let grants = "/v1/orgs/acme/repos/app/grants";
    let bob = api.principal_id("bob").await;
    for uri in [
        "/v1/orgs/acme/members".to_owned(),
        "/v1/orgs/acme/members?principal=".to_owned(),
        "/v1/orgs/acme/members?principal=bob".to_owned(),
        // A UUID of version 4 is no principal id.
        "/v1/orgs/acme/members?principal=01234567-89ab-4def-8123-456789abcdef".to_owned(),
        grants.to_owned(),
        format!("{grants}?principal={bob}&prefix="),
        format!("{grants}?principal={bob}&access=write"),
        format!("{grants}?principal={bob}&prefix=&access=owner"),
    ] {
        let reply = delete(&api, &ada, &uri).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{uri}");
        assert_eq!(reply.content_type, PROBLEM, "{uri}");
    }

    // The control: the complete queries are served.
    let grant = format!("{grants}?principal={bob}&prefix=&access=write");
    assert_eq!(
        delete(&api, &ada, &grant).await.status,
        StatusCode::NO_CONTENT
    );
    let member = format!("/v1/orgs/acme/members?principal={bob}");
    assert_eq!(
        delete(&api, &ada, &member).await.status,
        StatusCode::NO_CONTENT
    );
}

/// A router in the external administration mode, over the stores of `api`.
#[cfg(test)]
fn external_router(api: &Api) -> axum::Router {
    router(&api.stores, Administration::External)
}

#[tokio::test]
async fn refuses_every_member_operation_in_external_mode_with_403_saying_so() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let bob = api.principal_id("bob").await;
    let grant =
        json!({"principal": api.principal_id("bob").await, "prefix": "", "access": "write"});
    let operations = [
        (
            Method::PUT,
            "/v1/orgs/acme/members".to_owned(),
            Some(json!({"principal": api.principal_id("bob").await, "role": "member"})),
        ),
        (
            Method::DELETE,
            format!("/v1/orgs/acme/members?principal={bob}"),
            None,
        ),
        (
            Method::PUT,
            "/v1/orgs/acme/repos/app/grants".to_owned(),
            Some(grant),
        ),
        (
            Method::DELETE,
            format!("/v1/orgs/acme/repos/app/grants?principal={bob}&prefix=&access=write"),
            None,
        ),
        (Method::GET, "/v1/orgs/acme/members".to_owned(), None),
        (Method::GET, "/v1/orgs/acme/teams".to_owned(), None),
        (
            Method::GET,
            "/v1/orgs/acme/teams/web/members".to_owned(),
            None,
        ),
        (
            Method::GET,
            "/v1/orgs/acme/repos/app/grants".to_owned(),
            None,
        ),
    ];
    for (method, uri, body) in operations {
        let request = |token: Option<&str>| {
            let mut builder = axum::http::Request::builder()
                .method(method.clone())
                .uri(&uri)
                .header(axum::http::header::CONTENT_TYPE, "application/json");
            if let Some(token) = token {
                builder =
                    builder.header(axum::http::header::AUTHORIZATION, format!("Bearer {token}"));
            }
            builder
                .body(axum::body::Body::from(
                    body.as_ref().map(ToString::to_string).unwrap_or_default(),
                ))
                .unwrap()
        };
        let response = tower::ServiceExt::oneshot(external_router(&api), request(Some(&ada)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{method} {uri}");
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let problem: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            problem["detail"], "members are administered outside codehub",
            "{method} {uri}"
        );
        // The control: without a token the same request is 401, not 403.
        let response = tower::ServiceExt::oneshot(external_router(&api), request(None))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "{method} {uri}"
        );
    }
}

/// A repositories port whose directory fails with a description that must stay inside.
struct Failing;

#[async_trait::async_trait]
impl Repositories for Failing {
    async fn create_organisation(
        &self,
        _caller: &app::domain::organisation::principal::Caller,
        _name: &OrganisationName,
    ) -> Result<(), RepositoriesError> {
        Err(failure())
    }

    async fn create_described_repository(
        &self,
        _caller: &app::domain::organisation::principal::Caller,
        _organisation: &OrganisationName,
        _repository: &RepositoryName,
        _description: &app::domain::organisation::description::Description,
    ) -> Result<RepositoryId, RepositoriesError> {
        Err(failure())
    }

    async fn repository(
        &self,
        _caller: &app::domain::organisation::principal::Caller,
        _organisation: &OrganisationName,
        _repository: &RepositoryName,
    ) -> Result<app::port::driving::organisation::repositories::RepositoryOverview, RepositoriesError>
    {
        Err(failure())
    }

    async fn describe_repository(
        &self,
        _caller: &app::domain::organisation::principal::Caller,
        _organisation: &OrganisationName,
        _repository: &RepositoryName,
        _description: &app::domain::organisation::description::Description,
    ) -> Result<app::port::driving::organisation::repositories::RepositoryOverview, RepositoriesError>
    {
        Err(failure())
    }

    async fn organisations(
        &self,
        _caller: &app::domain::organisation::principal::Caller,
        _request: &app::domain::organisation::listing::PageRequest<OrganisationName>,
    ) -> Result<
        app::domain::organisation::listing::Page<OrganisationName, OrganisationName>,
        RepositoriesError,
    > {
        Err(failure())
    }

    async fn find_repository(
        &self,
        _caller: &app::domain::organisation::principal::Caller,
        _organisation: &OrganisationName,
        _repository: &RepositoryName,
    ) -> Result<RepositoryId, RepositoriesError> {
        Err(failure())
    }

    async fn delete_repository(
        &self,
        _caller: &app::domain::organisation::principal::Caller,
        _organisation: &OrganisationName,
        _repository: &RepositoryName,
        _now: i64,
    ) -> Result<i64, RepositoriesError> {
        Err(failure())
    }

    async fn undelete_repository(
        &self,
        _caller: &app::domain::organisation::principal::Caller,
        _organisation: &OrganisationName,
        _repository: &RepositoryName,
    ) -> Result<RepositoryId, RepositoriesError> {
        Err(failure())
    }

    async fn delete_organisation(
        &self,
        _caller: &app::domain::organisation::principal::Caller,
        _name: &OrganisationName,
        _now: i64,
    ) -> Result<i64, RepositoriesError> {
        Err(failure())
    }

    async fn undelete_organisation(
        &self,
        _caller: &app::domain::organisation::principal::Caller,
        _name: &OrganisationName,
    ) -> Result<(), RepositoriesError> {
        Err(failure())
    }
}

#[cfg(test)]
fn failure() -> RepositoriesError {
    RepositoriesError::Directory(DirectoryError::Backend(
        "postgres://secret@db.internal/prod".to_owned(),
    ))
}

#[tokio::test]
async fn answers_a_backend_failure_with_500_and_no_internals() {
    let api = Api::new();
    let ada = api.token("ada");
    let router = router_with(&api.stores, Administration::BuiltIn, Arc::new(Failing));

    let reply = send(
        router,
        Method::POST,
        "/v1/orgs",
        Some(&ada),
        Some(json!({"name": "acme"})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(reply.content_type, PROBLEM);
    let text = reply.body.to_string();
    assert!(
        !text.contains("secret") && !text.contains("postgres"),
        "{text}"
    );
}

#[cfg(test)]
fn committed_document() -> Value {
    serde_json::from_str(api_spec::OPENAPI).unwrap()
}

#[cfg(test)]
fn job_document() -> Value {
    serde_json::from_str(api_spec::JOB_OPENAPI).unwrap()
}

#[tokio::test]
async fn answers_the_principal_its_token_identifies() {
    let api = Api::new();
    let token = api.token("ada");
    let reply = api.get("/v1/principal", &token).await;
    assert_eq!(reply.status, StatusCode::OK);
    let id = reply.body["id"].as_str().unwrap().to_owned();
    assert!(id.parse::<PrincipalId>().is_ok(), "{id}");
    assert_eq!(
        reply.body,
        json!({"id": id, "issuer": "https://id.test", "subject": "ada"})
    );
    // The same identity is the same principal on every call.
    assert_eq!(api.get("/v1/principal", &token).await.body["id"], id);

    // The control: a token the server does not know names no one.
    let refused = api.get("/v1/principal", "unknown").await;
    assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
}

#[cfg(test)]
const BOT: &str = "grn:root/iam/bot/0193f1d4-7c4e-7b2a-9d61-3f0c2a8e5b17";

#[tokio::test]
async fn answers_the_owners_principal_and_the_bot_acting_for_it() {
    let api = Api::new();
    let own = api.get("/v1/principal", &api.token("ada")).await;

    let reply = api.get("/v1/principal", &api.bot_token("ada", BOT)).await;

    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        reply.body,
        json!({
            "id": own.body["id"],
            "issuer": "https://id.test",
            "subject": "ada",
            "actor": {"issuer": "https://id.test", "subject": BOT},
        })
    );
    // The control: the owner's own token answers no actor, as before `act` was read.
    assert_eq!(own.body.get("actor"), None);
}

#[tokio::test]
async fn answers_the_bot_that_opened_a_workspace_and_started_a_run() {
    let api = Api::new();
    let ada = api.token("ada");
    let bot = api.bot_token("ada", BOT);
    api.repository(&ada, "acme").await;
    let actor = json!({"issuer": "https://id.test", "subject": BOT});

    let opened = api.send(Method::PUT, WORK, Some(&bot), None).await;
    api.stage(&bot, "acme", "work", "src/a.txt", "a\n").await;
    let started = api
        .post(
            &format!("{RUNS}/drafts/work/runs"),
            &bot,
            json!({"command": "make"}),
        )
        .await;

    assert_eq!(opened.status, StatusCode::OK, "{}", opened.body);
    assert_eq!(opened.body["actor"], actor);
    assert_eq!(api.get(WORK, &ada).await.body["actor"], actor);
    assert_eq!(started.status, StatusCode::OK, "{}", started.body);
    assert_eq!(started.body["actor"], actor);
    let id = started.body["id"].as_u64().unwrap();
    assert_eq!(
        api.get(&format!("{RUNS}/runs/{id}"), &ada).await.body["actor"],
        actor
    );
    // The control: the owner's own workspace and run answer no actor.
    let own = "/v1/orgs/acme/repos/app/drafts/own";
    let opened = api.send(Method::PUT, own, Some(&ada), None).await;
    assert_eq!(opened.status, StatusCode::OK, "{}", opened.body);
    assert_eq!(opened.body.get("actor"), None);
    api.stage(&ada, "acme", "own", "src/a.txt", "a\n").await;
    let started = api
        .post(
            &format!("{RUNS}/drafts/own/runs"),
            &ada,
            json!({"command": "make"}),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.body);
    assert_eq!(started.body.get("actor"), None);
}

#[tokio::test]
async fn serves_the_committed_openapi_document() {
    let api = Api::new();
    let served = api.send(Method::GET, "/v1/openapi.json", None, None).await;
    assert_eq!(served.status, StatusCode::OK);
    assert_eq!(served.body, committed_document());
    assert_eq!(served.body["openapi"], "3.1.0");
}

/// Each holder stays exactly one of `Holder`'s shapes with a field the document does not name, so
/// that adding one later breaks no reader that checks answers against it.
#[test]
fn a_holder_with_a_field_added_is_still_one_of_its_shapes() {
    let document = committed_document();
    let schemas = &document["components"]["schemas"];
    let shapes = ["PrincipalHolder", "TeamHolder"];
    for shape in shapes {
        let mut holder = serde_json::Map::new();
        for field in schemas[shape]["required"].as_array().unwrap() {
            holder.insert(field.as_str().unwrap().to_owned(), Value::Null);
        }
        holder.insert("added_later".to_owned(), Value::Null);
        let matched: Vec<&str> = shapes
            .into_iter()
            .filter(|of| {
                let schema = &schemas[*of];
                let required = schema["required"].as_array().unwrap();
                let closed = schema["additionalProperties"] == Value::Bool(false);
                required
                    .iter()
                    .all(|field| holder.contains_key(field.as_str().unwrap()))
                    && (!closed
                        || holder
                            .keys()
                            .all(|field| schema["properties"].get(field).is_some()))
            })
            .collect();
        assert_eq!(matched, [shape]);
    }
    let alternatives: Vec<&str> = schemas["Holder"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|one| one["$ref"].as_str().unwrap())
        .collect();
    assert_eq!(
        alternatives,
        shapes.map(|shape| format!("#/components/schemas/{shape}"))
    );
}

/// The method and path template of each operation the codehub document describes.
#[cfg(test)]
fn documented() -> BTreeSet<(String, String)> {
    operations(&committed_document())
}

/// The method and path template of each operation `document` describes.
#[cfg(test)]
fn operations(document: &Value) -> BTreeSet<(String, String)> {
    let mut operations = BTreeSet::new();
    for (path, item) in document["paths"].as_object().unwrap() {
        for method in item.as_object().unwrap().keys() {
            operations.insert((method.clone(), path.clone()));
        }
    }
    operations
}

#[tokio::test]
async fn documents_the_403_of_creating_an_organisation() {
    let document = committed_document();
    let forbidden = &document["paths"]["/v1/orgs"]["post"]["responses"]["403"];
    assert_eq!(
        forbidden["content"]["application/problem+json"]["schema"]["$ref"],
        "#/components/schemas/Problem"
    );
    // The control: the member operations' 403 has the same schema, and the 409 sits beside it.
    let members = &document["paths"]["/v1/orgs/{org}/members"]["put"]["responses"]["403"];
    assert_eq!(
        forbidden["content"]["application/problem+json"],
        members["content"]["application/problem+json"]
    );
    assert!(document["paths"]["/v1/orgs"]["post"]["responses"]["409"].is_object());
}

#[tokio::test]
async fn documents_the_404_of_creating_a_repository() {
    let document = committed_document();
    let responses = &document["paths"]["/v1/orgs/{org}/repos"]["post"]["responses"];
    assert_eq!(
        responses["404"]["content"]["application/problem+json"]["schema"]["$ref"],
        "#/components/schemas/Problem"
    );
    // The control: the 403 and the 409 beside it stay documented.
    assert!(responses["403"].is_object());
    assert!(responses["409"].is_object());
}

#[tokio::test]
async fn documents_no_request_body_on_a_delete_operation() {
    let document = committed_document();
    let mut deletes = 0;
    for item in document["paths"].as_object().unwrap().values() {
        if let Some(operation) = item.get("delete") {
            deletes += 1;
            assert!(operation.get("requestBody").is_none(), "{operation}");
        }
    }
    // The control: the document has delete operations, and a put keeps its body.
    assert_eq!(deletes, 19);
    assert!(document["paths"]["/v1/orgs/{org}/members"]["put"]["requestBody"].is_object());
}

#[tokio::test]
async fn documents_every_route_and_routes_every_documented_operation() {
    let routed: BTreeSet<(String, String)> = adapter_http::ROUTES
        .iter()
        .chain(adapter_http::REGISTRY_ROUTES)
        .chain(adapter_http::NPM_ROUTES)
        .chain(adapter_http::RUNNER_ROUTES)
        .chain(adapter_http::HEALTH_ROUTES)
        .chain(adapter_http::METRICS_ROUTES)
        .chain(adapter_http::JWKS_ROUTES)
        .chain(adapter_http::REGISTRY_JWKS_ROUTES)
        .chain(adapter_http::JOB_KEYS_ROUTES)
        .flat_map(|(path, methods)| {
            methods.iter().map(|method| {
                let path = path
                    .replace("{*path}", "{path}")
                    .replace("{*name}", "{name}");
                ((*method).to_owned(), path)
            })
        })
        .collect();
    let documented = documented();
    assert_eq!(routed, documented);

    // The router answers each documented operation: an unrouted one would be 404 or 405, not
    // the 401 of a handler that wants a token (the document needs none).
    let api = Api::new();
    for (method, template) in &documented {
        let mut uri = String::new();
        let mut rest = template.as_str();
        while let Some((before, after)) = rest.split_once('{') {
            uri.push_str(before);
            uri.push('x');
            rest = after.split_once('}').map_or("", |(_, tail)| tail);
        }
        uri.push_str(rest);
        let method = Method::from_bytes(method.to_uppercase().as_bytes()).unwrap();
        if uri == "/metrics" {
            // Its body is text, not JSON: the scrape test below reads it.
            assert_eq!(scrape("/metrics").await.0, StatusCode::OK);
            continue;
        }
        if uri.starts_with("/.well-known/") || uri == "/registry/jwks.json" {
            // Their routers hold a signer, not the API: the JWKS tests read them.
            continue;
        }
        let probe = uri == "/healthz" || uri == "/readyz";
        let reply = if probe {
            send(health(None), method.clone(), &uri, None, None).await
        } else {
            api.send(method.clone(), &uri, None, None).await
        };
        let expected = if uri == "/v1/openapi.json" || probe {
            StatusCode::OK
        } else {
            StatusCode::UNAUTHORIZED
        };
        assert_eq!(reply.status, expected, "{method} {uri}");
    }

    // The control: a route the document does not have is not routed.
    let unknown = api.send(Method::GET, "/v1/nothing", None, None).await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(unknown.content_type, PROBLEM);
}

#[tokio::test]
async fn documents_the_job_routes_under_v1_job_in_the_job_document_alone() {
    let routed: BTreeSet<(String, String)> = adapter_http::JOB_ROUTES
        .iter()
        .flat_map(|(path, methods)| {
            methods
                .iter()
                .map(|method| ((*method).to_owned(), (*path).to_owned()))
        })
        .collect();
    let described = operations(&job_document());
    assert_eq!(routed, described);
    assert!(routed.is_disjoint(&documented()), "{routed:?}");
    assert!(routed.iter().all(|(_, path)| path.starts_with("/v1/job/")));
    assert_eq!(job_document()["info"]["title"], "codehub job API");

    // Each is routed: the handler asks for the job token.
    let api = Api::new();
    for (method, template) in &described {
        let method = Method::from_bytes(method.to_uppercase().as_bytes()).unwrap();
        let uri = template.replace("{id}", "1");
        let reply = api.send(method.clone(), &uri, None, None).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{method} {uri}");
    }
    // The control: the job API is no longer under the runner API.
    for uri in ["/v1/runner/job/1", "/v1/runner/job/1/uploads"] {
        let before = api.send(Method::GET, uri, None, None).await;
        assert_eq!(before.status, StatusCode::NOT_FOUND, "{uri}");
    }
}

/// A scrape that renders a fixed text.
#[cfg(test)]
struct Rendered(&'static str);

#[cfg(test)]
impl adapter_http::Scrape for Rendered {
    fn render(&self) -> String {
        self.0.to_owned()
    }
}

/// The status, content type and text of a GET of `uri` from the `/metrics` router, sent with no
/// token.
#[cfg(test)]
async fn scrape(uri: &str) -> (StatusCode, String, String) {
    use tower::ServiceExt;
    let router = adapter_http::metrics_router(Arc::new(Rendered("codehub_up 1\n")));
    let request = axum::http::Request::builder()
        .uri(uri)
        .body(axum::body::Body::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .map(|value| value.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        content_type,
        String::from_utf8(bytes.to_vec()).unwrap(),
    )
}

#[tokio::test]
async fn serves_the_scrape_outside_v1_without_a_token_and_only_from_its_router() {
    let (status, content_type, text) = scrape("/metrics").await;
    assert_eq!(status, StatusCode::OK);
    assert!(content_type.starts_with("text/plain"), "{content_type}");
    assert_eq!(text, "codehub_up 1\n");

    // The controls: the API routers do not serve it, and a `/v1` path is not the scrape.
    let api = Api::new();
    let absent = api.send(Method::GET, "/metrics", None, None).await;
    assert_eq!(absent.status, StatusCode::NOT_FOUND);
    assert_eq!(scrape("/v1/metrics").await.0, StatusCode::NOT_FOUND);
}

/// Readiness that holds, or fails with `reason`.
#[cfg(test)]
struct Dependencies(Option<&'static str>);

#[cfg(test)]
#[async_trait::async_trait]
impl adapter_http::Readiness for Dependencies {
    async fn check(&self) -> Result<(), adapter_http::NotReady> {
        self.0
            .map_or(Ok(()), |reason| Err(adapter_http::NotReady(reason)))
    }
}

#[cfg(test)]
fn health(failing: Option<&'static str>) -> axum::Router {
    router_ready(&Api::new().stores, Arc::new(Dependencies(failing)))
}

#[tokio::test]
async fn answers_the_probes_without_a_token() {
    for path in ["/healthz", "/readyz"] {
        let reply = send(health(None), Method::GET, path, None, None).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}");
    }
}

#[tokio::test]
async fn serves_the_probes_from_the_router_of_the_whole_api() {
    let api = Api::new();
    for path in ["/healthz", "/readyz"] {
        let reply = api.send(Method::GET, path, None, None).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}");
    }
    // The control: a path no route has is still answered by the fallback.
    let unknown = api.send(Method::GET, "/nothing", None, None).await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(unknown.content_type, PROBLEM);
}

#[tokio::test]
async fn answers_readyz_with_503_and_the_reason_where_a_dependency_does_not_answer() {
    let reason = "PostgreSQL did not answer";
    let not_ready = send(health(Some(reason)), Method::GET, "/readyz", None, None).await;
    assert_eq!(not_ready.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(not_ready.content_type, PROBLEM);
    assert_eq!(not_ready.body["status"], 503);
    assert_eq!(not_ready.body["detail"], reason);
    // The controls: liveness depends on nothing, so it holds beside the failure, and the same
    // route answers 200 where the dependencies answer.
    let live = send(health(Some(reason)), Method::GET, "/healthz", None, None).await;
    assert_eq!(live.status, StatusCode::OK);
    let ready = send(health(None), Method::GET, "/readyz", None, None).await;
    assert_eq!(ready.status, StatusCode::OK);
}

#[cfg(test)]
const CHECKS: &str = "/v1/orgs/acme/repos/app/changesets";

/// Registers `name` as a runner of acme offering `labels`, as ada, and returns its token.
#[cfg(test)]
async fn register_runner(api: &Api, ada: &str, name: &str, labels: &[&str]) -> String {
    let reply = api
        .post(
            "/v1/orgs/acme/runners",
            ada,
            json!({"principal": api.principal_id(name).await, "labels": labels}),
        )
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    api.token(name)
}

/// Lands a file as ada and returns the changeset, whose tree defines one blocking check `lint`
/// wanting `linux`, so that landing queued it.
#[cfg(test)]
async fn landed_with_a_check(api: &Api, ada: &str) -> String {
    landed_with_checks(api, ada, &[("lint", &["linux"])]).await
}

/// Lands a file as ada and returns the changeset, whose tree defines `checks`, so that landing
/// queued them in order.
#[cfg(test)]
async fn landed_with_checks(api: &Api, ada: &str, checks: &[(&str, &[&str])]) -> String {
    api.repository(ada, "acme").await;
    api.stage(ada, "acme", "d", "src/a.txt", "one\n").await;
    land_checks(api, ada, "d", checks).await
}

/// Stages a check file defining `checks` in the draft `draft` of ada, lands the draft and returns
/// the changeset.
#[cfg(test)]
async fn land_checks(api: &Api, ada: &str, draft: &str, checks: &[(&str, &[&str])]) -> String {
    api.stage(
        ada,
        "acme",
        draft,
        ".codehub/checks.toml",
        &api.checks_file(checks),
    )
    .await;
    let landed = api.land(ada, "acme", draft).await;
    assert_eq!(landed.status, StatusCode::OK, "{}", landed.body);
    landed.body["changeset"].as_str().unwrap().to_owned()
}

#[cfg(test)]
async fn claim(api: &Api, runner: &str) -> Reply {
    api.post("/v1/runner/jobs/claim", runner, json!({})).await
}

#[tokio::test]
async fn registers_lists_and_removes_a_runner() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;

    let created = api
        .post(
            "/v1/orgs/acme/runners",
            &ada,
            json!({"principal": api.principal_id("r1").await, "labels": ["linux"], "repository": "app"}),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED);
    let id = created.body["id"].as_u64().unwrap();
    let repository = api.repository_id("acme").await.value();
    assert_eq!(created.body["repository_id"], repository);
    assert_eq!(created.body["labels"], json!(["linux"]));

    let listed = api.get("/v1/orgs/acme/runners", &ada).await;
    assert_eq!(listed.status, StatusCode::OK);
    assert_eq!(listed.body["runners"].as_array().unwrap().len(), 1);
    assert_eq!(listed.body["runners"][0]["id"], id);
    assert_eq!(
        listed.body["runners"][0]["principal"],
        api.principal_id("r1").await
    );

    // Only an admin administers runners.
    let denied = api.get("/v1/orgs/acme/runners", &bob).await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN);
    assert_eq!(denied.content_type, PROBLEM);
    let missing = api
        .post(
            "/v1/orgs/acme/runners",
            &ada,
            json!({"principal": api.principal_id("r2").await, "labels": [], "repository": "nope"}),
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    let uri = format!("/v1/orgs/acme/runners/{id}");
    let removed = api.send(Method::DELETE, &uri, Some(&ada), None).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT);
    let again = api.send(Method::DELETE, &uri, Some(&ada), None).await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
    let listed = api.get("/v1/orgs/acme/runners", &ada).await;
    assert!(listed.body["runners"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn creates_changes_lists_and_removes_a_pool_and_refuses() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;
    let pools = "/v1/orgs/acme/pools";
    let new = json!({"name": "builders", "kinds": "checks", "least_isolation": "container"});

    let unstated = json!({"name": "other", "kinds": "checks"});
    let refused = api.post(pools, &ada, unstated).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    let denied = api.post(pools, &bob, new.clone()).await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN);
    let created = api.post(pools, &ada, new.clone()).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["repository_ids"], Value::Null);
    let taken = api.post(pools, &ada, new).await;
    assert_eq!(taken.status, StatusCode::CONFLICT);

    let one = "/v1/orgs/acme/pools/builders";
    let rules = json!({"repositories": ["app"], "kinds": "both", "least_isolation": "vm"});
    let changed = api.send(Method::PUT, one, Some(&ada), Some(rules)).await;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    let listed = api.get(pools, &ada).await;
    assert_eq!(listed.body["pools"], json!([changed.body]));

    let r1 = api.principal_id("r1").await;
    let registered = api
        .post(
            "/v1/orgs/acme/runners",
            &ada,
            json!({"principal": r1, "labels": [], "pool": "builders"}),
        )
        .await;
    assert_eq!(
        registered.status,
        StatusCode::CREATED,
        "{}",
        registered.body
    );
    let weak = claim(&api, &api.token("r1")).await;
    assert_eq!(weak.status, StatusCode::FORBIDDEN, "{}", weak.body);
    let members = api.get(&format!("{one}/runners"), &ada).await;
    assert_eq!(members.body["runners"][0]["principal"], r1);
    let used = api.send(Method::DELETE, one, Some(&ada), None).await;
    assert_eq!(used.status, StatusCode::CONFLICT);

    let id = registered.body["id"].as_u64().unwrap();
    let uri = format!("/v1/orgs/acme/runners/{id}");
    api.send(Method::DELETE, &uri, Some(&ada), None).await;
    let removed = api.send(Method::DELETE, one, Some(&ada), None).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn claims_a_job_with_a_grant_for_each_file() {
    let api = Api::new();
    let ada = api.token("ada");
    let changeset = landed_with_a_check(&api, &ada).await;
    let runner = register_runner(&api, &ada, "r1", &["linux"]).await;

    let claimed = claim(&api, &runner).await;
    assert_eq!(claimed.status, StatusCode::OK, "{}", claimed.body);
    assert_eq!(claimed.body["organisation"], "acme");
    assert_eq!(claimed.body["changeset"], changeset);
    assert_eq!(claimed.body["check"]["id"], "lint");
    assert_eq!(claimed.body["check"]["command"], "true");
    assert_eq!(claimed.body["check"]["timeout"], 60);
    assert_eq!(claimed.body["heartbeat_interval"], 10);
    let files = claimed.body["files"].as_array().unwrap();
    let paths: BTreeSet<&str> = files
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, BTreeSet::from([".codehub/checks.toml", "src/a.txt"]));
    let file = |path: &str| files.iter().find(|file| file["path"] == path).unwrap();
    let source = file("src/a.txt");
    assert_eq!(
        source["address"],
        "sha256:2c8b08da5ce60398e1f19af0e5dccc744df274b826abe585eaba68c525434806"
    );
    assert_eq!(source["executable"], false);
    assert_eq!(api.download("acme", &source["download"]).await, "one\n");
    let definitions = file(".codehub/checks.toml");
    assert_eq!(definitions["executable"], false);
    assert_eq!(
        api.download("acme", &definitions["download"]).await,
        api.checks_file(&[("lint", &["linux"])])
    );
}

#[tokio::test]
async fn answers_no_content_when_the_hold_ends_without_a_job() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let runner = register_runner(&api, &ada, "r1", &["linux"]).await;

    let started = Instant::now();
    let claimed = claim(&api, &runner).await;
    assert_eq!(claimed.status, StatusCode::NO_CONTENT);
    assert!(started.elapsed() >= HOLD, "{:?}", started.elapsed());
}

#[tokio::test]
async fn hands_a_job_queued_during_the_hold_to_the_waiting_claim() {
    let api = Api::new();
    let ada = api.token("ada");
    landed_with_a_check(&api, &ada).await;
    let runner = register_runner(&api, &ada, "r1", &["windows"]).await;

    let waiting = claim(&api, &runner);
    let queue = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        land_checks(&api, &ada, "e", &[("late", &["windows"])]).await;
    };
    let (claimed, ()) = tokio::join!(waiting, queue);
    assert_eq!(claimed.status, StatusCode::OK, "{}", claimed.body);
    assert_eq!(claimed.body["check"]["id"], "late");
}

#[tokio::test]
async fn refuses_an_unregistered_principal_on_every_runner_call() {
    let api = Api::new();
    let ada = api.token("ada");
    landed_with_a_check(&api, &ada).await;
    let stranger = api.token("stranger");
    let body = json!({"status": "passed", "exit_code": 0, "output_tail": ""});
    for (uri, body) in [
        ("/v1/runner/jobs/claim", json!({})),
        ("/v1/runner/jobs/1/heartbeat", json!({})),
        ("/v1/runner/jobs/1/result", body),
    ] {
        let reply = api.post(uri, &stranger, body).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{uri}");
        assert_eq!(reply.content_type, PROBLEM, "{uri}");
    }
}

#[tokio::test]
async fn answers_not_found_for_a_job_the_caller_does_not_hold() {
    let api = Api::new();
    let ada = api.token("ada");
    landed_with_a_check(&api, &ada).await;
    let holder = register_runner(&api, &ada, "holder", &["linux"]).await;
    let other = register_runner(&api, &ada, "other", &["linux"]).await;
    let id = claim(&api, &holder).await.body["id"].as_u64().unwrap();

    let heartbeat = api
        .post(
            &format!("/v1/runner/jobs/{id}/heartbeat"),
            &other,
            json!({}),
        )
        .await;
    assert_eq!(heartbeat.status, StatusCode::NOT_FOUND);
    let result = api
        .post(
            &format!("/v1/runner/jobs/{id}/result"),
            &other,
            json!({"status": "passed", "exit_code": 0, "output_tail": ""}),
        )
        .await;
    assert_eq!(result.status, StatusCode::NOT_FOUND);
    // The control: the holder is told to continue.
    let held = api
        .post(
            &format!("/v1/runner/jobs/{id}/heartbeat"),
            &holder,
            json!({}),
        )
        .await;
    assert_eq!(held.status, StatusCode::OK);
    assert_eq!(held.body, json!({"action": "continue"}));
}

#[tokio::test]
async fn tells_a_runner_to_stop_a_cancelled_job() {
    let api = Api::new();
    let ada = api.token("ada");
    landed_with_a_check(&api, &ada).await;
    let runner = register_runner(&api, &ada, "r1", &["linux"]).await;
    let id = claim(&api, &runner).await.body["id"].as_u64().unwrap();
    let cancel = format!("/v1/orgs/acme/repos/app/jobs/{id}/cancel");

    // A stranger to the repository cannot cancel; the admin can, once.
    let bob = api.token("bob");
    let denied = api.post(&cancel, &bob, json!({})).await;
    assert_eq!(denied.status, StatusCode::NOT_FOUND);
    let cancelled = api.post(&cancel, &ada, json!({})).await;
    assert_eq!(cancelled.status, StatusCode::NO_CONTENT);
    let heartbeat = api
        .post(
            &format!("/v1/runner/jobs/{id}/heartbeat"),
            &runner,
            json!({}),
        )
        .await;
    assert_eq!(heartbeat.status, StatusCode::OK);
    assert_eq!(
        heartbeat.body,
        json!({"action": "stop", "reason": "cancelled"})
    );

    let again = api.post(&cancel, &ada, json!({})).await;
    assert_eq!(again.status, StatusCode::CONFLICT);
    let unknown = api
        .post("/v1/orgs/acme/repos/app/jobs/999/cancel", &ada, json!({}))
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn lists_the_checks_of_a_changeset_through_a_run() {
    let api = Api::new();
    let ada = api.token("ada");
    let changeset = landed_with_a_check(&api, &ada).await;
    let uri = format!("{CHECKS}/{changeset}/checks");

    let queued = api.get(&uri, &ada).await;
    assert_eq!(queued.status, StatusCode::OK, "{}", queued.body);
    let check = &queued.body["checks"][0];
    assert_eq!(check["name"], "lint");
    assert_eq!(check["blocking"], true);
    assert_eq!(check["labels"], json!(["linux"]));
    assert_eq!(check["state"], "queued");
    assert_eq!(check["exit_code"], Value::Null);
    assert_eq!(check["revert"], Value::Null);

    let runner = register_runner(&api, &ada, "r1", &["linux"]).await;
    let id = claim(&api, &runner).await.body["id"].as_u64().unwrap();
    let running = api.get(&uri, &ada).await;
    assert_eq!(running.body["checks"][0]["state"], "running");
    assert!(running.body["checks"][0]["deadline"].is_i64());
    assert!(running.body["checks"][0]["lease_expires_at"].is_i64());

    let reported = api
        .post(
            &format!("/v1/runner/jobs/{id}/result"),
            &runner,
            json!({"status": "failed", "exit_code": 3, "output_tail": "boom\n"}),
        )
        .await;
    assert_eq!(reported.status, StatusCode::NO_CONTENT);
    let failed = api.get(&uri, &ada).await;
    assert_eq!(failed.body["checks"][0]["state"], "failed");
    assert_eq!(failed.body["checks"][0]["exit_code"], 3);
    assert_eq!(failed.body["checks"][0]["output_tail"], "boom\n");
    // A failed blocking check reverts the changeset, and the listing says what landed.
    let revert = &failed.body["checks"][0]["revert"];
    assert_eq!(revert["outcome"], "landed");
    assert!(revert["changeset"].is_string(), "{revert}");

    let malformed = api.get(&format!("{CHECKS}/nope/checks"), &ada).await;
    assert_eq!(malformed.status, StatusCode::BAD_REQUEST);
    let bob = api.token("bob");
    let hidden = api.get(&uri, &bob).await;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND);

    // A revert that failed after its reservation is listed with its reason.
    api.record_failed_revert(id, "revert not landed: log down")
        .await;
    let listed = api.get(&uri, &ada).await;
    assert_eq!(
        listed.body["checks"][0]["revert"],
        json!({"outcome": "failed", "reason": "revert not landed: log down"})
    );
}

#[tokio::test]
async fn serves_last_green_once_the_blocking_checks_pass() {
    let api = Api::new();
    let ada = api.token("ada");
    let changeset = landed_with_a_check(&api, &ada).await;
    let uri = "/v1/orgs/acme/repos/app/refs/last-green";

    let unset = api.get(uri, &ada).await;
    assert_eq!(unset.status, StatusCode::NOT_FOUND);
    assert_eq!(unset.content_type, PROBLEM);

    let runner = register_runner(&api, &ada, "r1", &["linux"]).await;
    let id = claim(&api, &runner).await.body["id"].as_u64().unwrap();
    let reported = api
        .post(
            &format!("/v1/runner/jobs/{id}/result"),
            &runner,
            json!({"status": "passed", "output_tail": "ok\n"}),
        )
        .await;
    assert_eq!(reported.status, StatusCode::NO_CONTENT);

    let set = api.get(uri, &ada).await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(
        set.body,
        json!({"name": "last-green", "changeset": changeset})
    );
    let unknown = api.get("/v1/orgs/acme/repos/app/refs/nothing", &ada).await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn serves_a_folder_last_green_once_its_checks_pass() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    api.stage(
        &ada,
        "acme",
        "d",
        "src/.codehub/checks.toml",
        &api.checks_file(&[("lint", &["linux"])]),
    )
    .await;
    let landed = api.land(&ada, "acme", "d").await;
    assert_eq!(landed.status, StatusCode::OK, "{}", landed.body);
    let uri = "/v1/orgs/acme/repos/app/refs/last-green/src";

    let unset = api.get(uri, &ada).await;
    assert_eq!(unset.status, StatusCode::NOT_FOUND);

    let runner = register_runner(&api, &ada, "r1", &["linux"]).await;
    let id = claim(&api, &runner).await.body["id"].as_u64().unwrap();
    let reported = api
        .post(
            &format!("/v1/runner/jobs/{id}/result"),
            &runner,
            json!({"status": "passed", "output_tail": "ok\n"}),
        )
        .await;
    assert_eq!(reported.status, StatusCode::NO_CONTENT);

    let set = api.get(uri, &ada).await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(
        set.body,
        json!({"name": "last-green/src", "changeset": landed.body["changeset"]})
    );
}

#[tokio::test]
async fn serves_main_once_a_changeset_has_landed() {
    let api = Api::new();
    let ada = api.token("ada");
    let uri = "/v1/orgs/acme/repos/app/refs/main";
    let changeset = landed_with_a_check(&api, &ada).await;
    let set = api.get(uri, &ada).await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(set.body, json!({"name": "main", "changeset": changeset}));
}

#[tokio::test]
async fn reports_each_outcome_as_its_own_state() {
    let api = Api::new();
    let ada = api.token("ada");
    let changeset = landed_with_checks(
        &api,
        &ada,
        &[
            ("lint", &["linux"]),
            ("two", &["linux"]),
            ("three", &["linux"]),
        ],
    )
    .await;
    let uri = format!("{CHECKS}/{changeset}/checks");
    let runner = register_runner(&api, &ada, "r1", &["linux"]).await;

    // Each status is its own outcome; no exit code stays null rather than 0.
    for (name, status, exit_code) in [
        ("lint", "cancelled", Value::Null),
        ("two", "timed_out", Value::Null),
        ("three", "failed", json!(7)),
    ] {
        // The earlier jobs are finished, so the claim hands out this one.
        let claimed = claim(&api, &runner).await;
        assert_eq!(claimed.body["check"]["id"], name, "{}", claimed.body);
        let id = claimed.body["id"].as_u64().unwrap();
        let body = if exit_code.is_null() {
            json!({"status": status, "output_tail": ""})
        } else {
            json!({"status": status, "exit_code": exit_code, "output_tail": ""})
        };
        let reported = api
            .post(&format!("/v1/runner/jobs/{id}/result"), &runner, body)
            .await;
        assert_eq!(reported.status, StatusCode::NO_CONTENT, "{status}");
        let listed = api.get(&uri, &ada).await;
        let shown = listed.body["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|check| check["name"] == name)
            .unwrap();
        assert_eq!(shown["state"], status);
        assert_eq!(shown["exit_code"], exit_code, "{status}");
    }
}

#[cfg(test)]
const WORK: &str = "/v1/orgs/acme/repos/app/drafts/work";

#[tokio::test]
async fn snapshots_a_symlink_that_keeps_inside_and_refuses_one_that_climbs_out() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let opened = api.send(Method::PUT, WORK, Some(&ada), None).await;
    assert_eq!(opened.status, StatusCode::OK);

    let out = api.upload(&ada, "acme", "work", "../../etc").await;
    let refused = api
        .post(
            &format!("{WORK}/snapshot"),
            &ada,
            json!({"changes": [
                {"path": "lib/up", "action": "file", "kind": "symlink", "content": out},
            ]}),
        )
        .await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert!(
        refused.body["detail"]
            .as_str()
            .unwrap()
            .contains("climbs above the repository root"),
        "{}",
        refused.body
    );

    // The control: a target one level up from `lib/` is recorded, and read back as a link.
    let inside = api.upload(&ada, "acme", "work", "../b").await;
    let taken = api
        .post(
            &format!("{WORK}/snapshot"),
            &ada,
            json!({"changes": [
                {"path": "lib/up", "action": "file", "kind": "symlink", "content": inside},
            ]}),
        )
        .await;
    assert_eq!(taken.status, StatusCode::NO_CONTENT);
    let read = api.get(WORK, &ada).await;
    let changes = read.body["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["path"], "lib/up");
    assert_eq!(changes[0]["kind"], "symlink");
    assert_eq!(api.download("acme", &changes[0]["download"]).await, "../b");
}

#[tokio::test]
async fn opens_snapshots_diffs_restores_and_lands_a_workspace() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    api.stage(&ada, "acme", "base", "a.txt", "one\ntwo\n").await;
    api.stage(&ada, "acme", "base", "b.txt", "b\n").await;
    assert_eq!(api.land(&ada, "acme", "base").await.status, StatusCode::OK);

    let opened = api.send(Method::PUT, WORK, Some(&ada), None).await;
    assert_eq!(opened.status, StatusCode::OK);
    assert_eq!(opened.body["description"], "");
    assert_eq!(opened.body["changes"], json!([]));
    assert!(opened.body["base"].is_string());

    let described = api
        .put(
            &format!("{WORK}/description"),
            &ada,
            json!({"description": "Edit a"}),
        )
        .await;
    assert_eq!(described.status, StatusCode::NO_CONTENT);

    let edited = api.upload(&ada, "acme", "work", "one\n2\n").await;
    let added = api.upload(&ada, "acme", "work", "c\n").await;
    let snapshot = api
        .post(
            &format!("{WORK}/snapshot"),
            &ada,
            json!({"changes": [
                {"path": "a.txt", "action": "file", "kind": "regular", "content": edited},
                {"path": "b.txt", "action": "delete"},
                {"path": "c.txt", "action": "file", "kind": "executable", "content": added},
            ]}),
        )
        .await;
    assert_eq!(snapshot.status, StatusCode::NO_CONTENT);

    let read = api.get(WORK, &ada).await;
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.body["description"], "Edit a");
    let changes = read.body["changes"].as_array().unwrap();
    let summary: Vec<(&str, &str, &str, bool)> = changes
        .iter()
        .map(|change| {
            (
                change["path"].as_str().unwrap(),
                change["status"].as_str().unwrap(),
                change["kind"].as_str().unwrap(),
                change["download"].is_object(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("a.txt", "modified", "regular", true),
            ("b.txt", "deleted", "regular", false),
            ("c.txt", "added", "executable", true),
        ]
    );
    assert_eq!(
        api.download("acme", &changes[0]["download"]).await,
        "one\n2\n"
    );

    let diff = api.get(&format!("{WORK}/diff?path=a.txt"), &ada).await;
    assert_eq!(diff.status, StatusCode::OK);
    assert_eq!(
        diff.body["diffs"],
        json!([{
            "path": "a.txt",
            "status": "modified",
            "diff": {
                "type": "lines",
                "unified": "--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 @@\n one\n-two\n+2\n",
            },
        }])
    );
    let all = api.get(&format!("{WORK}/diff"), &ada).await;
    assert_eq!(all.body["diffs"].as_array().unwrap().len(), 3);

    // Restoring a path, and restoring one that is unchanged, both answer 204.
    for _ in 0..2 {
        let restored = delete(&api, &ada, &format!("{WORK}/changes/b.txt")).await;
        assert_eq!(restored.status, StatusCode::NO_CONTENT);
    }
    let read = api.get(WORK, &ada).await;
    assert_eq!(read.body["changes"].as_array().unwrap().len(), 2);

    // Landing without a message takes the description.
    let landed = api.post(&format!("{WORK}/land"), &ada, json!({})).await;
    assert_eq!(landed.status, StatusCode::OK);
    let changeset = landed.body["changeset"].as_str().unwrap();
    let file = api
        .get(
            &format!("/v1/orgs/acme/repos/app/files/a.txt?at={changeset}"),
            &ada,
        )
        .await;
    assert_eq!(file.status, StatusCode::OK);
}

#[tokio::test]
async fn answers_a_missing_workspace_with_404_and_a_bad_snapshot_with_its_reason() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;
    add_member(&api, &ada, "acme", "bob", "member").await;
    grant(&api, Method::PUT, &ada, "bob", "src").await;

    let snapshot_uri = format!("{WORK}/snapshot");
    let description_uri = format!("{WORK}/description");
    let diff_uri = format!("{WORK}/diff");
    let restore_uri = format!("{WORK}/changes/src/a");
    for reply in [
        api.get(WORK, &bob).await,
        api.get(&diff_uri, &bob).await,
        api.put(&description_uri, &bob, json!({"description": "d"}))
            .await,
        delete(&api, &bob, &restore_uri).await,
        api.post(&snapshot_uri, &bob, json!({"changes": []})).await,
    ] {
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert_eq!(reply.content_type, PROBLEM);
    }

    assert_eq!(
        api.send(Method::PUT, WORK, Some(&bob), None).await.status,
        StatusCode::OK
    );
    let content = api.upload(&bob, "acme", "work", "x\n").await;
    let file =
        |path: &str| json!({"path": path, "action": "file", "kind": "regular", "content": content});
    let snapshot = |changes: Value| {
        let (api, bob, uri) = (&api, &bob, &snapshot_uri);
        async move { api.post(uri, bob, json!({"changes": changes})).await }
    };

    // One path bob may not write refuses the snapshot whole.
    let denied = snapshot(json!([file("src/a"), file("docs/b")])).await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN);
    assert_eq!(denied.body["paths"], json!(["docs/b"]));
    assert_eq!(api.get(WORK, &bob).await.body["changes"], json!([]));

    // Content that was never uploaded, and a path named twice, are 400.
    let missing = Address::of(b"never").to_string();
    let absent = json!({"path": "src/c", "action": "file", "kind": "regular", "content": missing});
    assert_eq!(
        snapshot(json!([file("src/a"), absent])).await.status,
        StatusCode::BAD_REQUEST
    );
    let twice = json!([file("src/a"), {"path": "src/a", "action": "delete"}]);
    assert_eq!(snapshot(twice).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(api.get(WORK, &bob).await.body["changes"], json!([]));

    // The control: the permitted path alone applies.
    assert_eq!(
        snapshot(json!([file("src/a")])).await.status,
        StatusCode::NO_CONTENT
    );
    let held = api.get(WORK, &bob).await;
    assert_eq!(held.body["changes"].as_array().unwrap().len(), 1);
}

/// A stage and a snapshot carrying `if` are recorded only where every precondition holds; a
/// failed one is 409 naming each failed path, an unknown type or a missing `entry` is 400, and a
/// precondition on a path the caller may not read is refused as that read (ADR 0103).
#[tokio::test]
async fn stages_and_snapshots_only_where_their_preconditions_hold() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;
    add_member(&api, &ada, "acme", "bob", "member").await;
    grant(&api, Method::PUT, &ada, "bob", "src").await;
    api.stage(&ada, "acme", "base", "a.txt", "one\n").await;
    assert_eq!(api.land(&ada, "acme", "base").await.status, StatusCode::OK);

    let one = api.upload(&ada, "acme", "work", "one\n").await;
    let two = api.upload(&ada, "acme", "work", "two\n").await;
    let three = api.upload(&ada, "acme", "work", "three\n").await;
    let holds = |path: &str, content: &str| json!({"type": "path", "path": path, "entry": {"kind": "regular", "content": content}});
    let stage_uri = format!("{WORK}/files/a.txt");
    let stage = |content: &str, preconditions: Value| {
        let body = json!({"kind": "regular", "content": content, "if": preconditions});
        let (api, ada, uri) = (&api, &ada, &stage_uri);
        async move { api.put(uri, ada, body).await }
    };
    let held = || async { api.get(WORK, &ada).await.body["changes"].clone() };

    // The draft opens on the base, whose a.txt the precondition names.
    let staged = stage(&two, json!([holds("a.txt", &one)])).await;
    assert_eq!(staged.status, StatusCode::NO_CONTENT);
    assert_eq!(held().await[0]["content"], json!(two));

    // The draft now holds two, so a stage computed from one is refused and records nothing.
    let refused = stage(&three, json!([holds("a.txt", &one)])).await;
    assert_eq!(refused.status, StatusCode::CONFLICT);
    assert_eq!(refused.content_type, PROBLEM);
    assert_eq!(refused.body["paths"], json!(["a.txt"]));
    assert_eq!(held().await[0]["content"], json!(two));

    // A type the server does not know, and a `path` precondition without `entry`, are 400.
    let unknown = stage(&three, json!([{"type": "ref", "ref": "main"}])).await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
    let no_entry = stage(&three, json!([{"type": "path", "path": "a.txt"}])).await;
    assert_eq!(no_entry.status, StatusCode::BAD_REQUEST);
    assert_eq!(held().await[0]["content"], json!(two));

    // A snapshot names every failed path at once and applies nothing.
    let snapshot_uri = format!("{WORK}/snapshot");
    let changes = json!([
        {"path": "a.txt", "action": "file", "kind": "regular", "content": three},
        {"path": "b.txt", "action": "file", "kind": "regular", "content": one},
    ]);
    let failed = api
        .post(
            &snapshot_uri,
            &ada,
            json!({"changes": changes, "if": [holds("a.txt", &one), holds("b.txt", &one)]}),
        )
        .await;
    assert_eq!(failed.status, StatusCode::CONFLICT);
    assert_eq!(failed.body["paths"], json!(["a.txt", "b.txt"]));
    assert_eq!(held().await.as_array().unwrap().len(), 1);

    // Control: what the draft holds, two at a.txt and nothing at b.txt, lets it through.
    let applied = api
        .post(
            &snapshot_uri,
            &ada,
            json!({"changes": changes, "if": [
                holds("a.txt", &two),
                {"type": "path", "path": "b.txt", "entry": null},
            ]}),
        )
        .await;
    assert_eq!(applied.status, StatusCode::NO_CONTENT);
    let contents: Vec<Value> = held()
        .await
        .as_array()
        .unwrap()
        .iter()
        .map(|change| change["content"].clone())
        .collect();
    assert_eq!(contents, [json!(three), json!(one)]);

    // bob may write src and not read docs: a precondition on docs is refused as reading it.
    let bob_uri = "/v1/orgs/acme/repos/app/drafts/mine/files/src/a";
    let x = api.upload(&bob, "acme", "mine", "x\n").await;
    let hidden = api
        .put(
            bob_uri,
            &bob,
            json!({"kind": "regular", "content": x, "if": [
                {"type": "path", "path": "docs/secret", "entry": null},
            ]}),
        )
        .await;
    assert_eq!(hidden.status, StatusCode::FORBIDDEN);
    assert_eq!(hidden.body["paths"], json!(["docs/secret"]));
    let readable = api
        .put(
            bob_uri,
            &bob,
            json!({"kind": "regular", "content": x, "if": [
                {"type": "path", "path": "src/b", "entry": null},
            ]}),
        )
        .await;
    assert_eq!(readable.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn lists_the_files_of_a_changeset_that_the_caller_may_read() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;
    api.stage(&ada, "acme", "base", "src/a", "a\n").await;
    api.stage(&ada, "acme", "base", "src/deep/c", "c\n").await;
    api.stage(&ada, "acme", "base", "docs/d", "d\n").await;
    let landed = api.land(&ada, "acme", "base").await.body["changeset"]
        .as_str()
        .unwrap()
        .to_owned();
    let uri = format!("/v1/orgs/acme/repos/app/changesets/{landed}/files");

    let all = api.get(&uri, &ada).await;
    assert_eq!(all.status, StatusCode::OK);
    let files = all.body["files"].as_array().unwrap();
    let paths: Vec<&str> = files
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["docs/d", "src/a", "src/deep/c"]);
    assert_eq!(files[1]["kind"], "regular");
    assert_eq!(files[1]["content"], address("a\n"));
    assert_eq!(api.download("acme", &files[1]["download"]).await, "a\n");

    let src = api.get(&format!("{uri}?prefix=src"), &ada).await;
    assert_eq!(src.body["files"].as_array().unwrap().len(), 2);

    // An unknown changeset is 404.
    let unknown = format!(
        "/v1/orgs/acme/repos/app/changesets/{}/files",
        address("nothing")
    );
    assert_eq!(api.get(&unknown, &ada).await.status, StatusCode::NOT_FOUND);

    // bob reads src only: docs/d is left out of the listing, which still answers.
    add_member(&api, &ada, "acme", "bob", "member").await;
    grant(&api, Method::PUT, &ada, "bob", "src").await;
    let readable = api.get(&uri, &bob).await;
    assert_eq!(readable.status, StatusCode::OK);
    let paths: Vec<&str> = readable.body["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["src/a", "src/deep/c"]);
    // Nothing readable under the prefix is an empty listing.
    let unreadable = api.get(&format!("{uri}?prefix=docs"), &bob).await;
    assert_eq!(unreadable.status, StatusCode::OK);
    assert_eq!(unreadable.body, json!({"files": []}));
}

const RUNS: &str = "/v1/orgs/acme/repos/app";

#[tokio::test]
async fn starts_reads_waits_for_and_cancels_a_run() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    api.stage(&ada, "acme", "work", "src/a.txt", "a\n").await;
    let start = format!("{RUNS}/drafts/work/runs");

    let started = api
        .post(
            &start,
            &ada,
            json!({"command": "make", "prefix": "src", "add": ["src/new"], "outputs": ["out"]}),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.body);
    assert_eq!(started.body["state"], "queued");
    assert_eq!(started.body["command"], "make");
    assert_eq!(started.body["prefix"], "src");
    assert_eq!(started.body["result"], Value::Null);
    let id = started.body["id"].as_u64().unwrap();
    let uri = format!("{RUNS}/runs/{id}");

    // An invalid path, an add outside the prefix and a wait over the bound are 400.
    for body in [
        json!({"command": "make", "add": ["a//b"]}),
        json!({"command": "make", "prefix": "src", "add": ["docs/x"]}),
        json!({"command": ""}),
    ] {
        let refused = api.post(&start, &ada, body).await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    }
    let too_long = api.get(&format!("{uri}?wait=61"), &ada).await;
    assert_eq!(too_long.status, StatusCode::BAD_REQUEST);

    // Another principal, a member who may read the repository, is told the run does not exist,
    // on every route.
    add_member(&api, &ada, "acme", "bob", "member").await;
    assert_eq!(
        grant_access(&api, &ada, "bob", "read").await,
        StatusCode::NO_CONTENT
    );
    let bob = api.token("bob");
    let files = format!("{uri}/files");
    for reply in [
        api.get(&uri, &bob).await,
        api.post(&format!("{uri}/cancel"), &bob, json!({})).await,
        api.get(&files, &bob).await,
    ] {
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }
    let latest = format!("{RUNS}/drafts/work/runs/latest");
    assert_eq!(api.get(&latest, &ada).await.status, StatusCode::NOT_FOUND);
    let listed = api.get(&files, &ada).await;
    assert_eq!(listed.status, StatusCode::OK);
    assert_eq!(listed.body, json!({"files": []}));

    // A read that waits returns when the run ends, not when the wait does.
    let began = Instant::now();
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(150)).await;
        api.post(&format!("{uri}/cancel"), &ada, json!({})).await
    };
    let waiting = format!("{uri}?wait=10");
    let (waited, cancelled) = tokio::join!(api.get(&waiting, &ada), cancel);
    assert_eq!(cancelled.status, StatusCode::OK);
    assert!(began.elapsed() < Duration::from_secs(5));
    assert_eq!(waited.status, StatusCode::OK);
    assert_eq!(waited.body["state"], "ended");
    assert_eq!(waited.body["result"]["outcome"], "cancelled");
    assert_eq!(waited.body["result"]["write_back"]["reason"], "cancelled");

    let again = api.post(&format!("{uri}/cancel"), &ada, json!({})).await;
    assert_eq!(again.status, StatusCode::CONFLICT);
    let latest = api.get(&latest, &ada).await;
    assert_eq!(latest.status, StatusCode::OK);
    assert_eq!(latest.body["id"], id);
}

#[cfg(test)]
async fn grant_access(api: &Api, admin: &str, name: &str, access: &str) -> StatusCode {
    api.send(
        Method::PUT,
        "/v1/orgs/acme/repos/app/grants",
        Some(admin),
        Some(json!({
            "principal": api.principal_id(name).await,
            "prefix": "",
            "access": access,
        })),
    )
    .await
    .status
}

#[tokio::test]
async fn refuses_a_run_to_a_caller_without_the_run_action() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    add_member(&api, &ada, "acme", "bob", "member").await;
    grant_access(&api, &ada, "bob", "write").await;
    let bob = api.token("bob");
    let start = format!("{RUNS}/drafts/work/runs");
    api.stage(&ada, "acme", "work", "a.txt", "a\n").await;
    api.stage(&bob, "acme", "work", "a.txt", "a\n").await;
    let first = api.post(&start, &ada, json!({"command": "make"})).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);

    let refused = api.post(&start, &bob, json!({"command": "make"})).await;

    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    // Control: once granted the run action, bob's run is accepted, and the refusal queued
    // nothing: it took the next identifier.
    assert_eq!(
        grant_access(&api, &ada, "bob", "run").await,
        StatusCode::NO_CONTENT
    );
    let accepted = api.post(&start, &bob, json!({"command": "make"})).await;
    assert_eq!(accepted.status, StatusCode::OK, "{}", accepted.body);
    assert_eq!(
        accepted.body["id"].as_u64().unwrap(),
        first.body["id"].as_u64().unwrap() + 1
    );
}

/// A run's report, which exited with `changes`, as a runner sends it.
#[cfg(test)]
fn run_report(changes: Value) -> Value {
    json!({
        "outcome": "exited",
        "exit_code": 0,
        "stdout": null,
        "stderr": null,
        "objects": {"downloaded": 2, "from_cache": 1},
        "outputs": [],
        "caches": [],
        "changes": changes,
        "refused": [],
    })
}

#[tokio::test]
async fn hands_a_run_to_a_host_runner_which_reports_it_and_the_changes_are_written_back() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    api.stage(&ada, "acme", "work", "src/a.txt", "a\n").await;
    api.stage(&ada, "acme", "work", "src/gone", "g\n").await;
    let runner = register_runner(&api, &ada, "bot", &[]).await;
    let started = api
        .post(
            &format!("{RUNS}/drafts/work/runs"),
            &ada,
            json!({"command": "make", "outputs": ["out"]}),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.body);
    let id = started.body["id"].as_u64().unwrap();

    // An executor the server does not know is refused, and the run stays queued for the next.
    let unknown = api
        .post(
            "/v1/runner/jobs/claim",
            &runner,
            json!({"executor": "other"}),
        )
        .await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST, "{}", unknown.body);
    // The kubernetes executor is known (ADR 0096).
    let claimed = api
        .post(
            "/v1/runner/jobs/claim",
            &runner,
            json!({"executor": "kubernetes"}),
        )
        .await;
    assert_eq!(claimed.status, StatusCode::OK, "{}", claimed.body);
    assert_eq!(claimed.body["id"], id);
    assert_eq!(claimed.body["command"], "make");
    assert_eq!(claimed.body["draft"], "work");
    assert_eq!(claimed.body["outputs"], json!(["out"]));
    assert_eq!(claimed.body["env"]["CODEHUB_DRAFT"], "work");
    assert_eq!(claimed.body["files"][0]["path"], "src/a.txt");
    assert!(claimed.body["files"][0]["download"]["url"].is_string());

    // The job agent uploads what the run left, over the job API.
    let token = claimed.body["token"].as_str().unwrap();
    let address = api.upload_for_job(token, "acme", id, "b\n").await;
    let out = api.upload_for_job(token, "acme", id, "made\n").await;
    let mut report = run_report(json!([
        {"path": "src/a.txt", "kind": "regular", "address": address},
        {"path": "src/gone", "kind": "deleted", "address": null},
    ]));
    report["stdout"] = json!({"address": out, "cut": false});
    let reported = api
        .post(&format!("/v1/runner/jobs/{id}/result"), &runner, report)
        .await;
    assert_eq!(reported.status, StatusCode::NO_CONTENT, "{}", reported.body);

    let ended = api.get(&format!("{RUNS}/runs/{id}"), &ada).await;
    assert_eq!(ended.body["state"], "ended", "{}", ended.body);
    let result = &ended.body["result"];
    assert_eq!(result["outcome"], "exited");
    assert_eq!(result["objects"]["downloaded"], 2);
    assert_eq!(result["write_back"]["outcome"], "written");
    assert_eq!(
        result["write_back"]["paths"],
        json!(["src/a.txt", "src/gone"])
    );
    assert_eq!(result["changes"][0]["address"], address);
    assert_eq!(result["stdout"]["address"], out);
    assert_eq!(result["stdout"]["cut"], false);
    assert_eq!(result["stdout"]["download"]["method"], "GET");
    assert!(result["stdout"]["download"]["url"].is_string());
    assert_eq!(result["stderr"], Value::Null);
    // The run is over: a second report is refused.
    let again = api
        .post(
            &format!("/v1/runner/jobs/{id}/result"),
            &runner,
            run_report(json!([])),
        )
        .await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn takes_the_object_counts_in_a_checks_result_and_refuses_a_report_of_the_other_kind() {
    let api = Api::new();
    let ada = api.token("ada");
    let changeset = landed_with_a_check(&api, &ada).await;
    let runner = register_runner(&api, &ada, "bot", &["linux"]).await;
    let claimed = claim(&api, &runner).await;
    assert_eq!(claimed.status, StatusCode::OK, "{}", claimed.body);
    assert_eq!(claimed.body["changeset"], changeset);
    let id = claimed.body["id"].as_u64().unwrap();

    // The report of a run, for a job that is a check's.
    let wrong = api
        .post(
            &format!("/v1/runner/jobs/{id}/result"),
            &runner,
            run_report(json!([])),
        )
        .await;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST, "{}", wrong.body);

    let result = api
        .post(
            &format!("/v1/runner/jobs/{id}/result"),
            &runner,
            json!({
                "status": "passed",
                "exit_code": 0,
                "output_tail": "",
                "objects": {"downloaded": 1, "from_cache": 0},
            }),
        )
        .await;
    assert_eq!(result.status, StatusCode::NO_CONTENT, "{}", result.body);
}

/// Starts a run of a workspace of `acme` holding `src/a.txt`, and has `runner` claim it; returns its
/// identifier and job token.
#[cfg(test)]
async fn claimed_run(api: &Api, ada: &str, runner: &str) -> (u64, String) {
    api.stage(ada, "acme", "work", "src/a.txt", "a\n").await;
    let started = api
        .post(
            &format!("{RUNS}/drafts/work/runs"),
            ada,
            json!({"command": "make"}),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.body);
    let claimed = api
        .post("/v1/runner/jobs/claim", runner, json!({"executor": "host"}))
        .await;
    assert_eq!(claimed.status, StatusCode::OK, "{}", claimed.body);
    (
        started.body["id"].as_u64().unwrap(),
        claimed.body["token"].as_str().unwrap().to_owned(),
    )
}

#[tokio::test]
async fn refuses_a_run_report_that_changes_a_path_the_run_could_not_change_and_stores_nothing() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let runner = register_runner(&api, &ada, "bot", &[]).await;
    let (id, token) = claimed_run(&api, &ada, &runner).await;
    let address = api.upload_for_job(&token, "acme", id, "b\n").await;
    let result = format!("/v1/runner/jobs/{id}/result");

    // A path the run was not sent and may not add.
    let unsent = run_report(json!([
        {"path": "src/unsent", "kind": "regular", "address": address},
    ]));
    let refused = api.post(&result, &runner, unsent).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    assert!(
        refused.body["detail"]
            .as_str()
            .unwrap()
            .contains("src/unsent"),
        "{}",
        refused.body
    );
    let held = api.get(&format!("{RUNS}/runs/{id}"), &ada).await;
    assert_eq!(held.body["state"], "running", "{}", held.body);

    // Control: a path the run was sent is taken.
    let sent = run_report(json!([
        {"path": "src/a.txt", "kind": "regular", "address": address},
    ]));
    let taken = api.post(&result, &runner, sent).await;
    assert_eq!(taken.status, StatusCode::NO_CONTENT, "{}", taken.body);
}

/// A job's acceptances of uploads past its burst are answered 429 with `Retry-After`, in a bucket
/// of the job's own (issue #502).
#[tokio::test]
async fn answers_too_many_requests_past_the_accept_burst_of_a_job() {
    let api = Api::new();
    let ada = api.token("ada");
    landed_with_checks(&api, &ada, &[("one", &["linux"]), ("two", &["linux"])]).await;
    let runner = register_runner(&api, &ada, "r1", &["linux"]).await;
    let (id, token) = claim_with_token(&api, &runner).await;
    let (other, other_token) = claim_with_token(&api, &runner).await;
    let limits = Limits {
        accepts: AcceptRate::new(NonZeroU32::MIN, NonZeroU32::MIN),
        ..common::limits()
    };
    let limited = router_limited(
        &api.stores,
        state(&api.stores, Administration::BuiltIn).authentication,
        limits,
    );
    let accept = |job: u64, token: &str| {
        let (limited, token) = (limited.clone(), token.to_owned());
        async move {
            send(
                limited,
                Method::POST,
                &format!("/v1/job/{job}/uploads/accept"),
                Some(&token),
                Some(json!({"uploads": []})),
            )
            .await
        }
    };

    // A token that is not the job's is refused before the bucket is counted.
    for _ in 0..3 {
        let foreign = accept(id, &other_token).await;
        assert_eq!(foreign.status, StatusCode::UNAUTHORIZED, "{}", foreign.body);
    }
    assert_eq!(accept(id, &token).await.status, StatusCode::OK);
    let refused = accept(id, &token).await;
    assert_eq!(refused.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(refused.retry_after, "1");
    // The control: another job has a bucket of its own.
    assert_eq!(accept(other, &other_token).await.status, StatusCode::OK);
}

/// Both requests for upload grants, the user API's and the job API's, take at most 1,000 contents,
/// as an acceptance takes at most 1,000 uploads (issue #502).
#[tokio::test]
async fn refuses_more_than_a_thousand_contents_in_one_request_for_grants() {
    let api = Api::new();
    let ada = api.token("ada");
    landed_with_a_check(&api, &ada).await;
    let runner = register_runner(&api, &ada, "bot", &["linux"]).await;
    let (id, token) = claim_with_token(&api, &runner).await;
    let contents = |count: usize| {
        (0..count)
            .map(|index| json!({"address": Address::of(index.to_string().as_bytes()).to_string(), "size": 1}))
            .collect::<Vec<Value>>()
    };
    let draft = |count: usize| {
        let (api, ada) = (&api, &ada);
        async move {
            api.post(
                "/v1/orgs/acme/repos/app/uploads",
                ada,
                json!({"draft": "work", "contents": contents(count)}),
            )
            .await
        }
    };
    let job = |count: usize| {
        let (api, token) = (&api, &token);
        async move {
            api.post(
                &format!("/v1/job/{id}/uploads"),
                token,
                json!({"files": contents(count)}),
            )
            .await
        }
    };

    for refused in [draft(1001).await, job(1001).await] {
        assert_eq!(
            refused.status,
            StatusCode::BAD_REQUEST,
            "{}",
            refused.body["detail"]
        );
        assert!(
            refused.body["detail"].as_str().unwrap().contains("1000"),
            "{}",
            refused.body["detail"]
        );
    }
    // The control: a thousand are granted.
    for granted in [draft(1000).await, job(1000).await] {
        assert_eq!(granted.status, StatusCode::OK, "{}", granted.body["detail"]);
        assert_eq!(granted.body["grants"].as_array().unwrap().len(), 1000);
    }
}

/// A runner's report of a check's job that names files the job left is refused, so that the
/// runner learns they would be lost: only the job agent uploads and reports them, over the job
/// API; and the runner API grants no uploads (issue #502).
#[tokio::test]
async fn refuses_a_runners_report_of_a_check_that_names_files_and_grants_a_runner_no_upload() {
    let api = Api::new();
    let ada = api.token("ada");
    landed_with_a_check(&api, &ada).await;
    let runner = register_runner(&api, &ada, "bot", &["linux"]).await;
    let (id, token) = claim_with_token(&api, &runner).await;
    let made = api.upload_for_job(&token, "acme", id, "made\n").await;
    let result = format!("/v1/runner/jobs/{id}/result");
    let passed = |field: &str| {
        let mut body = json!({"status": "passed", "exit_code": 0, "output_tail": ""});
        if !field.is_empty() {
            body[field] = json!([{"path": "out", "address": made, "executable": false}]);
        }
        body
    };

    for field in ["outputs", "caches"] {
        let refused = api.post(&result, &runner, passed(field)).await;
        assert_eq!(
            refused.status,
            StatusCode::BAD_REQUEST,
            "{field}: {}",
            refused.body
        );
        assert!(
            refused.body["detail"]
                .as_str()
                .unwrap()
                .contains("job agent"),
            "{}",
            refused.body
        );
    }
    let uploads = api
        .post(
            &format!("/v1/runner/jobs/{id}/uploads"),
            &runner,
            json!({"files": [{"address": made, "size": 5}]}),
        )
        .await;
    assert_eq!(uploads.status, StatusCode::NOT_FOUND, "{}", uploads.body);

    // Control: a report that names none is taken.
    let taken = api.post(&result, &runner, passed("")).await;
    assert_eq!(taken.status, StatusCode::NO_CONTENT, "{}", taken.body);
}

/// A runner's report of a run that names files the run left is refused, as a check's is.
#[tokio::test]
async fn refuses_a_runners_report_of_a_run_that_names_files() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let runner = register_runner(&api, &ada, "bot", &[]).await;
    let (id, token) = claimed_run(&api, &ada, &runner).await;
    let made = api.upload_for_job(&token, "acme", id, "made\n").await;
    let result = format!("/v1/runner/jobs/{id}/result");

    for field in ["outputs", "caches"] {
        let mut report = run_report(json!([]));
        report[field] = json!([{"path": "out/a", "address": made, "executable": false}]);
        let refused = api.post(&result, &runner, report).await;
        assert_eq!(
            refused.status,
            StatusCode::BAD_REQUEST,
            "{field}: {}",
            refused.body
        );
    }
    let held = api.get(&format!("{RUNS}/runs/{id}"), &ada).await;
    assert_eq!(held.body["state"], "running", "{}", held.body);

    // Control: a report that names none is taken.
    let taken = api.post(&result, &runner, run_report(json!([]))).await;
    assert_eq!(taken.status, StatusCode::NO_CONTENT, "{}", taken.body);
}

#[tokio::test]
async fn refuses_an_exit_code_that_does_not_fit_the_outcome() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let runner = register_runner(&api, &ada, "bot", &[]).await;
    let (id, _) = claimed_run(&api, &ada, &runner).await;
    let result = format!("/v1/runner/jobs/{id}/result");

    let mut exited = run_report(json!([]));
    exited["exit_code"] = Value::Null;
    let without = api.post(&result, &runner, exited).await;
    assert_eq!(without.status, StatusCode::BAD_REQUEST, "{}", without.body);
    let mut timed_out = run_report(json!([]));
    timed_out["outcome"] = json!("timed_out");
    let with = api.post(&result, &runner, timed_out).await;
    assert_eq!(with.status, StatusCode::BAD_REQUEST, "{}", with.body);
    let held = api.get(&format!("{RUNS}/runs/{id}"), &ada).await;
    assert_eq!(held.body["state"], "running", "{}", held.body);

    // Control: an exit code with an exit is taken.
    let taken = api.post(&result, &runner, run_report(json!([]))).await;
    assert_eq!(taken.status, StatusCode::NO_CONTENT, "{}", taken.body);
}

/// The three calls of the job API for `job`, made with `token`, each with a body it accepts.
#[cfg(test)]
async fn job_api_statuses(api: &Api, job: u64, token: &str) -> [StatusCode; 3] {
    let base = format!("/v1/job/{job}");
    [
        api.get(&base, token).await.status,
        api.post(&format!("{base}/uploads"), token, json!({"files": []}))
            .await
            .status,
        api.post(&format!("{base}/result"), token, agent_report())
            .await
            .status,
    ]
}

/// A check job's report by its agent, of a command that exited with 0.
#[cfg(test)]
fn agent_report() -> Value {
    json!({"end": {"kind": "exited", "code": 0}, "output_tail": "ok\n"})
}

#[cfg(test)]
const REFUSED: [StatusCode; 3] = [StatusCode::UNAUTHORIZED; 3];

/// Claims a job as `runner` and returns its identifier and job token.
#[cfg(test)]
async fn claim_with_token(api: &Api, runner: &str) -> (u64, String) {
    let claimed = claim(api, runner).await;
    assert_eq!(claimed.status, StatusCode::OK, "{}", claimed.body);
    (
        claimed.body["id"].as_u64().unwrap(),
        claimed.body["token"].as_str().unwrap().to_owned(),
    )
}

#[tokio::test]
async fn serves_a_job_to_its_token_until_the_first_report() {
    let api = Api::new();
    let ada = api.token("ada");
    let changeset = landed_with_a_check(&api, &ada).await;
    let runner = register_runner(&api, &ada, "r1", &["linux"]).await;
    let (id, token) = claim_with_token(&api, &runner).await;
    assert_eq!(token.len(), 64);
    let base = format!("/v1/job/{id}");

    let described = api.get(&base, &token).await;
    assert_eq!(described.status, StatusCode::OK, "{}", described.body);
    assert_eq!(described.body["kind"], "check");
    assert_eq!(described.body["command"], "true");
    assert_eq!(described.body["env"]["CODEHUB_CHANGESET"], changeset);
    assert!(described.body["files"][0]["download"]["url"].is_string());

    let missing = Address::of(b"made\n").to_string();
    let granted = api
        .post(
            &format!("{base}/uploads"),
            &token,
            json!({"files": [{"address": missing, "size": 5}]}),
        )
        .await;
    assert_eq!(granted.status, StatusCode::OK, "{}", granted.body);
    assert_eq!(granted.body["grants"][0]["address"], missing);

    // A report naming an object the store lacks ends nothing.
    let mut unstored = agent_report();
    unstored["outputs"] = json!([{"path": "out", "address": missing, "executable": false}]);
    let refused = api.post(&format!("{base}/result"), &token, unstored).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);

    let heartbeat = format!("/v1/runner/jobs/{id}/heartbeat");
    let before = api.post(&heartbeat, &runner, json!({})).await;
    assert_eq!(before.body, json!({"action": "continue"}));
    let reported = api
        .post(&format!("{base}/result"), &token, agent_report())
        .await;
    assert_eq!(reported.status, StatusCode::NO_CONTENT, "{}", reported.body);
    let after = api.post(&heartbeat, &runner, json!({})).await;
    assert_eq!(after.body, json!({"action": "ended"}));

    // After the report the token is refused, a second report with it.
    assert_eq!(job_api_statuses(&api, id, &token).await, REFUSED);
}

#[tokio::test]
async fn refuses_the_job_api_to_every_other_token_and_the_job_token_elsewhere() {
    let api = Api::new();
    let ada = api.token("ada");
    landed_with_checks(&api, &ada, &[("one", &["linux"]), ("two", &["linux"])]).await;
    let runner = register_runner(&api, &ada, "r1", &["linux"]).await;
    let (id, token) = claim_with_token(&api, &runner).await;
    let (_, other) = claim_with_token(&api, &runner).await;

    for (name, wrong) in [
        ("the runner's", runner.as_str()),
        ("a user's", ada.as_str()),
        ("another job's", other.as_str()),
    ] {
        assert_eq!(job_api_statuses(&api, id, wrong).await, REFUSED, "{name}");
    }
    let elsewhere = claim(&api, &token).await;
    assert_eq!(elsewhere.status, StatusCode::UNAUTHORIZED);

    // The control: the job's own token is served.
    let described = api.get(&format!("/v1/job/{id}"), &token).await;
    assert_eq!(described.status, StatusCode::OK, "{}", described.body);
}

#[tokio::test]
async fn refuses_the_token_of_a_cancelled_job() {
    let api = Api::new();
    let ada = api.token("ada");
    landed_with_a_check(&api, &ada).await;
    let runner = register_runner(&api, &ada, "r1", &["linux"]).await;
    let (id, token) = claim_with_token(&api, &runner).await;
    let base = format!("/v1/job/{id}");
    assert_eq!(api.get(&base, &token).await.status, StatusCode::OK);

    let cancel = format!("/v1/orgs/acme/repos/app/jobs/{id}/cancel");
    let cancelled = api.post(&cancel, &ada, json!({})).await;
    assert_eq!(cancelled.status, StatusCode::NO_CONTENT);
    assert_eq!(job_api_statuses(&api, id, &token).await, REFUSED);
}

#[tokio::test]
async fn releases_a_held_job_and_refuses_its_token() {
    let api = Api::new();
    let ada = api.token("ada");
    landed_with_a_check(&api, &ada).await;
    let runner = register_runner(&api, &ada, "r1", &["linux"]).await;
    let other = register_runner(&api, &ada, "r2", &["linux"]).await;
    let (id, token) = claim_with_token(&api, &runner).await;
    let release = format!("/v1/runner/jobs/{id}/release");
    let held = |jobs: Value| api.post("/v1/runner/jobs/held", &runner, jobs);
    assert_eq!(
        held(json!({"jobs": [id, 999]})).await.body,
        json!({"held": [id]})
    );

    // Only the holder releases.
    let stranger = api.post(&release, &other, json!({})).await;
    assert_eq!(stranger.status, StatusCode::NOT_FOUND);
    let released = api.post(&release, &runner, json!({})).await;
    assert_eq!(released.status, StatusCode::NO_CONTENT, "{}", released.body);
    assert_eq!(job_api_statuses(&api, id, &token).await, REFUSED);
    assert_eq!(held(json!({"jobs": [id]})).await.body, json!({"held": []}));

    // It is not claimed again at once (ADR 0111), and its old token stays refused.
    assert_eq!(claim(&api, &other).await.status, StatusCode::NO_CONTENT);
    assert_eq!(job_api_statuses(&api, id, &token).await, REFUSED);
}

#[tokio::test]
async fn takes_a_runs_report_from_its_agent_and_answers_ended() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let runner = register_runner(&api, &ada, "bot", &[]).await;
    api.stage(&ada, "acme", "work", "src/a.txt", "a\n").await;
    let started = api
        .post(
            &format!("{RUNS}/drafts/work/runs"),
            &ada,
            json!({"command": "make"}),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.body);
    let (id, token) = claim_with_token(&api, &runner).await;
    let result = format!("/v1/job/{id}/result");

    let described = api.get(&format!("/v1/job/{id}"), &token).await;
    assert_eq!(described.body["kind"], "run", "{}", described.body);
    assert_eq!(described.body["env"]["CODEHUB_DRAFT"], "work");

    let wrong = api.post(&result, &token, agent_report()).await;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST, "{}", wrong.body);
    let mut report = run_report(json!([]));
    report["end"] = json!({"kind": "signalled", "signal": 9});
    let reported = api.post(&result, &token, report).await;
    assert_eq!(reported.status, StatusCode::NO_CONTENT, "{}", reported.body);

    let ended = api.get(&format!("{RUNS}/runs/{id}"), &ada).await;
    assert_eq!(ended.body["result"]["exit_code"], 137, "{}", ended.body);
    let heartbeat = api
        .post(
            &format!("/v1/runner/jobs/{id}/heartbeat"),
            &runner,
            json!({}),
        )
        .await;
    assert_eq!(heartbeat.body, json!({"action": "ended"}));
    assert_eq!(job_api_statuses(&api, id, &token).await, REFUSED);
}

#[cfg(test)]
const SECRETS: &str = "/v1/orgs/acme/repos/app/secrets";

/// Gives `name` the `access` grant on the whole of `acme/app`, as `admin`.
#[cfg(test)]
async fn grant_whole(api: &Api, admin: &str, name: &str, access: &str) {
    let reply = api
        .put(
            "/v1/orgs/acme/repos/app/grants",
            admin,
            json!({"principal": api.principal_id(name).await, "prefix": "", "access": access}),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
}

#[tokio::test]
async fn sets_lists_and_removes_job_secrets_and_never_answers_a_value() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let bob = api.token("bob");
    add_member(&api, &ada, "acme", "bob", "member").await;
    grant_whole(&api, &ada, "bob", "read").await;
    grant_whole(&api, &ada, "bob", "secrets").await;

    let set = api
        .put(
            &format!("{SECRETS}/NPM_TOKEN"),
            &bob,
            json!({"value": "npm-value"}),
        )
        .await;
    assert_eq!(set.status, StatusCode::NO_CONTENT, "{}", set.body);
    assert_eq!(set.body, Value::Null);
    let listed = api.get(SECRETS, &bob).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let updated_at = listed.body["secrets"][0]["updated_at"].as_i64();
    assert!(updated_at.is_some_and(|at| at > 0), "{}", listed.body);
    assert_eq!(
        listed.body,
        json!({"secrets": [{"name": "NPM_TOKEN", "updated_at": updated_at}]})
    );

    let bad_name = api
        .put(&format!("{SECRETS}/npm-token"), &bob, json!({"value": "v"}))
        .await;
    assert_eq!(bad_name.status, StatusCode::BAD_REQUEST);
    let reserved = api
        .put(
            &format!("{SECRETS}/LD_PRELOAD"),
            &bob,
            json!({"value": "v"}),
        )
        .await;
    assert_eq!(
        reserved.status,
        StatusCode::BAD_REQUEST,
        "{}",
        reserved.body
    );
    let bad_value = api
        .put(&format!("{SECRETS}/EMPTY"), &bob, json!({"value": ""}))
        .await;
    assert_eq!(bad_value.status, StatusCode::BAD_REQUEST);
    let quoted = api
        .put(
            &format!("{SECRETS}/NUMBER"),
            &bob,
            json!({"value": 123_456_789}),
        )
        .await;
    assert_eq!(quoted.status, StatusCode::BAD_REQUEST);
    assert!(
        !quoted.body.to_string().contains("123456789"),
        "{}",
        quoted.body
    );

    let removed = delete(&api, &bob, &format!("{SECRETS}/NPM_TOKEN")).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    let again = delete(&api, &bob, &format!("{SECRETS}/NPM_TOKEN")).await;
    assert_eq!(again.status, StatusCode::NOT_FOUND, "{}", again.body);
    assert_eq!(api.get(SECRETS, &bob).await.body, json!({"secrets": []}));
}

#[tokio::test]
async fn refuses_job_secrets_to_a_bot_acting_for_an_administrator() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let bot = api.bot_token("ada", "deployer");
    let uri = format!("{SECRETS}/TOKEN");

    let listed = api.get(SECRETS, &bot).await;
    assert_eq!(listed.status, StatusCode::FORBIDDEN, "{}", listed.body);
    let set = api.put(&uri, &bot, json!({"value": "v"})).await;
    assert_eq!(set.status, StatusCode::FORBIDDEN, "{}", set.body);
    let removed = delete(&api, &bot, &uri).await;
    assert_eq!(removed.status, StatusCode::FORBIDDEN, "{}", removed.body);
    assert_eq!(api.get(SECRETS, &ada).await.body, json!({"secrets": []}));
}

#[tokio::test]
async fn refuses_job_secrets_to_a_principal_without_the_secrets_action() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let bob = api.token("bob");
    add_member(&api, &ada, "acme", "bob", "member").await;
    grant_whole(&api, &ada, "bob", "write").await;
    let uri = format!("{SECRETS}/TOKEN");

    assert_eq!(api.get(SECRETS, &bob).await.status, StatusCode::FORBIDDEN);
    let set = api.put(&uri, &bob, json!({"value": "v"})).await;
    assert_eq!(set.status, StatusCode::FORBIDDEN);
    assert_eq!(delete(&api, &bob, &uri).await.status, StatusCode::FORBIDDEN);
    // A prefix grant of `secrets` is refused, as for every whole-repository action.
    let prefixed = api
        .put(
            "/v1/orgs/acme/repos/app/grants",
            &ada,
            json!({"principal": api.principal_id("bob").await, "prefix": "src", "access": "secrets"}),
        )
        .await;
    assert_eq!(prefixed.status, StatusCode::BAD_REQUEST);

    // The control: the same member with `secrets` is let through.
    grant_whole(&api, &ada, "bob", "secrets").await;
    let set = api.put(&uri, &bob, json!({"value": "v"})).await;
    assert_eq!(set.status, StatusCode::NO_CONTENT, "{}", set.body);
}

#[tokio::test]
async fn issues_a_check_job_its_identity_token_uncached_and_refuses_a_run() {
    let issuance = Arc::new(MemoryIdentityTokenIssuance::default());
    let api = Api::issuing_identity_tokens(Arc::clone(&issuance), "sts.example.com");
    let ada = api.token("ada");
    landed_with_a_check(&api, &ada).await;
    let runner = register_runner(&api, &ada, "r1", &["linux"]).await;
    let (id, token) = claim_with_token(&api, &runner).await;

    let issued = api
        .get(&format!("/v1/job/{id}/identity-token"), &token)
        .await;
    assert_eq!(issued.status, StatusCode::OK, "{}", issued.body);
    assert_eq!(issued.cache_control, "no-store");
    let claims = issuance
        .carried_by(issued.body["token"].as_str().unwrap())
        .unwrap();
    assert_eq!(
        (claims.job.value(), claims.audience.as_str(), claims.trusted),
        (id, "sts.example.com", true)
    );

    api.stage(&ada, "acme", "work", "src/b.txt", "b\n").await;
    let started = api
        .post(
            &format!("{RUNS}/drafts/work/runs"),
            &ada,
            json!({"command": "make"}),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.body);
    let bot = register_runner(&api, &ada, "bot", &[]).await;
    let (run, run_token) = claim_with_token(&api, &bot).await;
    let refused = api
        .get(&format!("/v1/job/{run}/identity-token"), &run_token)
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(refused.content_type, PROBLEM);
}

#[tokio::test]
async fn answers_404_for_an_identity_token_where_none_is_issued() {
    let api = Api::new();
    let ada = api.token("ada");
    landed_with_a_check(&api, &ada).await;
    let runner = register_runner(&api, &ada, "r1", &["linux"]).await;
    let (id, token) = claim_with_token(&api, &runner).await;

    let refused = api
        .get(&format!("/v1/job/{id}/identity-token"), &token)
        .await;
    assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.body);
    assert_eq!(refused.content_type, PROBLEM);
    // The control: the same claim's token is taken by the job API.
    let described = api.get(&format!("/v1/job/{id}"), &token).await;
    assert_eq!(described.status, StatusCode::OK, "{}", described.body);
}

#[tokio::test]
async fn hands_a_check_job_its_secrets_uncached_and_refuses_a_run() {
    let api = Api::new();
    let ada = api.token("ada");
    landed_with_a_check(&api, &ada).await;
    let set = api
        .put(
            &format!("{SECRETS}/DEPLOY_KEY"),
            &ada,
            json!({"value": "deploy-value"}),
        )
        .await;
    assert_eq!(set.status, StatusCode::NO_CONTENT, "{}", set.body);
    let runner = register_runner(&api, &ada, "r1", &["linux"]).await;
    let (id, token) = claim_with_token(&api, &runner).await;

    let handed = api.get(&format!("/v1/job/{id}/secrets"), &token).await;
    assert_eq!(handed.status, StatusCode::OK, "{}", handed.body);
    assert_eq!(
        handed.body,
        json!({"secrets": [{"name": "DEPLOY_KEY", "value": "deploy-value"}]})
    );
    assert_eq!(handed.cache_control, "no-store");

    api.stage(&ada, "acme", "work", "src/b.txt", "b\n").await;
    let started = api
        .post(
            &format!("{RUNS}/drafts/work/runs"),
            &ada,
            json!({"command": "make"}),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.body);
    let bot = register_runner(&api, &ada, "bot", &[]).await;
    let (run, run_token) = claim_with_token(&api, &bot).await;
    let refused = api.get(&format!("/v1/job/{run}/secrets"), &run_token).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert!(!refused.body.to_string().contains("deploy-value"));
}

/// `count` chunks of 512 KiB as a registration lists them, with the size they add up to.
#[cfg(test)]
fn registered_chunks(count: usize, seed: u8) -> (Vec<Vec<u8>>, Value, u64) {
    let chunks: Vec<Vec<u8>> = (0..count)
        .map(|index| vec![seed.wrapping_add(u8::try_from(index % 251).unwrap()); 512 * 1024])
        .collect();
    let listed: Vec<Value> = chunks
        .iter()
        .map(|chunk| json!({"address": Address::of(chunk).to_string(), "size": chunk.len()}))
        .collect();
    let size = chunks.iter().map(|chunk| chunk.len() as u64).sum();
    (chunks, Value::Array(listed), size)
}

#[tokio::test]
async fn answers_another_principals_registered_file_as_one_that_never_was() {
    let api = Api::new();
    let ada = api.token("ada");
    let bob = api.token("bob");
    api.repository(&ada, "acme").await;
    add_member(&api, &ada, "acme", "bob", "member").await;
    grant(&api, Method::PUT, &ada, "bob", "").await;
    let (_, chunks, size) = registered_chunks(17, 1);
    let registered = api
        .post(
            "/v1/orgs/acme/repos/app/uploads/files",
            &ada,
            json!({"draft": "work", "path": "big.bin", "size": size, "chunks": chunks}),
        )
        .await;
    assert_eq!(registered.status, StatusCode::OK, "{}", registered.body);
    assert_eq!(registered.body["state"], "missing");
    let id = registered.body["id"].as_str().unwrap();
    let file = format!("/v1/orgs/acme/repos/app/uploads/files/{id}");

    let others = api.get(&file, &bob).await;
    let never = api
        .get(
            &format!("/v1/orgs/acme/repos/app/uploads/files/{}", "0".repeat(32)),
            &bob,
        )
        .await;
    assert_eq!(others.status, StatusCode::NOT_FOUND, "{}", others.body);
    assert_eq!(others.body["detail"], never.body["detail"]);
    // The control: the registrant reads it, by the same id as registering it again answers.
    let own = api.get(&file, &ada).await;
    assert_eq!(own.status, StatusCode::OK, "{}", own.body);
    assert_eq!(own.body["state"], "missing");
    let again = api
        .post(
            "/v1/orgs/acme/repos/app/uploads/files",
            &ada,
            json!({"draft": "work", "path": "big.bin", "size": size, "chunks": chunks}),
        )
        .await;
    assert_eq!(again.body["id"], id);
}

#[tokio::test]
async fn reads_a_registration_past_the_body_limit_only_for_a_caller_who_may_draft() {
    let api = Api::new();
    let ada = api.token("ada");
    let carol = api.token("carol");
    api.repository(&ada, "acme").await;
    add_member(&api, &ada, "acme", "carol", "member").await;
    // About 2 MiB of chunks, above the 1 MiB the settings let other bodies hold. None was
    // uploaded, so none needs bytes.
    let chunks: Vec<Value> = (0_u32..24_000)
        .map(|index| {
            let address = Address::of(&index.to_be_bytes()).to_string();
            json!({"address": address, "size": 512 * 1024})
        })
        .collect();
    let size = 24_000 * 512 * 1024_u64;
    let body = json!({"draft": "work", "path": "big.bin", "size": size, "chunks": chunks});
    assert!(serde_json::to_vec(&body).unwrap().len() > 1 << 21);

    let read = api
        .post("/v1/orgs/acme/repos/app/uploads/files", &ada, body)
        .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body["state"], "missing");
    // Carol may read nothing here, so a body larger than any registration takes is not read: the
    // answer is the repository's 404, not 413.
    let larger: Vec<Value> = (0_u32..200_000)
        .map(|index| {
            let address = Address::of(&index.to_be_bytes()).to_string();
            json!({"address": address, "size": 512 * 1024})
        })
        .collect();
    let larger = json!({"draft": "work", "path": "big.bin", "size": 1, "chunks": larger});
    assert!(
        serde_json::to_vec(&larger).unwrap().len()
            > adapter_http::registration_body_bytes(
                app::port::driving::store::file_refusal::DEFAULT_MAX_FILE_SIZE
            )
    );
    let too_large = api
        .post(
            "/v1/orgs/acme/repos/app/uploads/files",
            &ada,
            larger.clone(),
        )
        .await;
    assert_eq!(too_large.status, StatusCode::PAYLOAD_TOO_LARGE);
    let unread = api
        .post("/v1/orgs/acme/repos/app/uploads/files", &carol, larger)
        .await;
    assert_eq!(unread.status, StatusCode::NOT_FOUND, "{}", unread.body);
}

#[tokio::test]
async fn records_a_runs_large_change_only_once_the_worker_has_named_it_for_the_run() {
    let api = Api::new();
    let ada = api.token("ada");
    api.repository(&ada, "acme").await;
    let runner = register_runner(&api, &ada, "bot", &[]).await;
    api.stage(&ada, "acme", "work", "src/a.txt", "a\n").await;
    let started = api
        .post(
            &format!("{RUNS}/drafts/work/runs"),
            &ada,
            json!({"command": "make", "add": ["big.bin"]}),
        )
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.body);
    let (id, token) = claim_with_token(&api, &runner).await;
    let repository = api.repository_id("acme").await;
    let (bytes, chunks, size) = registered_chunks(17, 3);
    let list = chunking::ChunkList::new(
        bytes
            .iter()
            .map(|chunk| chunking::Chunk {
                length: u32::try_from(chunk.len()).unwrap(),
                digest: *Address::of(chunk).digest(),
            })
            .collect(),
    )
    .unwrap();
    let list_address = Address::of(&list.encode()).to_string();
    // The chunks and the list accepted as content, as an earlier agent did.
    for content in bytes.iter().chain([&list.encode()]) {
        let address = Address::of(content).to_string();
        let granted = api
            .post(
                &format!("/v1/job/{id}/uploads"),
                &token,
                json!({"files": [{"address": address, "size": content.len()}]}),
            )
            .await;
        let upload: UploadId = granted.body["grants"][0]["upload"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        api.stores
            .objects
            .arrive(repository, upload, content.clone());
        api.post(
            &format!("/v1/job/{id}/uploads/accept"),
            &token,
            json!({"uploads": [upload.to_string()]}),
        )
        .await;
    }
    let mut report = run_report(json!([
        {"path": "big.bin", "kind": "regular", "address": list_address, "chunked": true},
    ]));
    report["end"] = json!({"kind": "exited", "code": 0});
    let result = format!("/v1/job/{id}/result");

    let unnamed = api.post(&result, &token, report.clone()).await;
    assert_eq!(unnamed.status, StatusCode::BAD_REQUEST, "{}", unnamed.body);
    let registered = api
        .post(
            &format!("/v1/job/{id}/uploads/files"),
            &token,
            json!({"size": size, "chunks": chunks}),
        )
        .await;
    assert_eq!(registered.body["state"], "pending", "{}", registered.body);
    let naming = app::use_case::store::large_files::LargeFileNaming {
        ports: app::use_case::store::upload::UploadPorts {
            incoming: api.stores.objects.clone(),
            objects: api.stores.objects.clone(),
            marks: api.stores.marks.clone(),
            holds: api.stores.holds.clone(),
        },
        environment: Arc::new(test_support::contract::RealTime),
    };
    assert!(naming.step().await.unwrap());
    let file = format!(
        "/v1/job/{id}/uploads/files/{}",
        registered.body["id"].as_str().unwrap()
    );
    let named = api.get(&file, &token).await;
    assert_eq!(named.body["state"], "accepted", "{}", named.body);

    // The control: the same report, once the file is named.
    let reported = api.post(&result, &token, report).await;
    assert_eq!(reported.status, StatusCode::NO_CONTENT, "{}", reported.body);
    let ended = api.get(&format!("{RUNS}/runs/{id}"), &ada).await;
    assert_eq!(
        ended.body["result"]["write_back"]["outcome"], "written",
        "{}",
        ended.body
    );
}
