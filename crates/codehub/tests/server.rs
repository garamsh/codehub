//! The shipped `codehub` binary against the services the checks run (`dev/test.env`):
//! PostgreSQL, MinIO and Dex. Each test starts its own process over a database of its own.

#[cfg(test)]
pub mod common;

use common::{Client, Server, TestDatabase, env, token};
use reqwest::{Method, StatusCode};
use serde_json::json;
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection};

const CONTENT: &str = "hello from codehub\n";

#[tokio::test]
async fn lands_a_file_and_reads_it_back() {
    let database = TestDatabase::new().await;
    let server = Server::start(&database);
    let alice = Client::new(&server.base, Some(token("alice").await));

    alice.create_repository("acme", "app").await;
    assert_eq!(alice.read_file("acme", "app", "docs/hello.txt").await, None);
    alice
        .land_file("acme", "app", "work", "docs/hello.txt", CONTENT)
        .await;

    assert_eq!(
        alice.read_file("acme", "app", "docs/hello.txt").await,
        Some(CONTENT.to_owned())
    );
}

#[tokio::test]
async fn refuses_a_request_without_a_token() {
    let database = TestDatabase::new().await;
    let server = Server::start(&database);
    let create = json!({"name": "acme"});

    let (status, _) = Client::new(&server.base, None)
        .send(Method::POST, "/v1/orgs", Some(create.clone()))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) = Client::new(&server.base, Some(token("alice").await))
        .send(Method::POST, "/v1/orgs", Some(create))
        .await;
    assert_eq!(status, StatusCode::CREATED);
}

/// The permissions of a deleted organisation change again only once it is restored.
#[tokio::test]
async fn answers_404_for_a_change_of_a_deleted_organisations_permissions() {
    let database = TestDatabase::new().await;
    let server = Server::start(&database);
    let alice = Client::new(&server.base, Some(token("alice").await));
    alice.create_repository("acme", "app").await;
    let make_team = || alice.send(Method::PUT, "/v1/orgs/acme/teams/crew", None);

    let (status, _) = alice.send(Method::DELETE, "/v1/orgs/acme", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, problem) = make_team().await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{problem}");
    assert_eq!(problem["detail"], "no organisation acme");

    let (status, _) = alice
        .send(Method::POST, "/v1/orgs/acme/undelete", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, problem) = make_team().await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{problem}");
}

#[tokio::test]
async fn exits_zero_on_sigterm() {
    let database = TestDatabase::new().await;
    let mut server = Server::start(&database);

    assert!(server.signal("TERM").success());
}

#[tokio::test]
async fn exits_zero_on_sigint() {
    let database = TestDatabase::new().await;
    let mut server = Server::start(&database);

    assert!(server.signal("INT").success());
}

#[tokio::test]
async fn answers_the_probes_without_a_token_while_its_dependencies_answer() {
    let database = TestDatabase::new().await;
    let server = Server::start(&database);
    let anonymous = Client::new(&server.base, None);

    for path in ["/healthz", "/readyz"] {
        let (status, _) = anonymous.send(Method::GET, path, None).await;
        assert_eq!(status, StatusCode::OK, "{path}");
    }
}

#[tokio::test]
async fn is_not_ready_once_postgresql_is_unreachable_and_still_alive() {
    let database = TestDatabase::new().await;
    let server = Server::start(&database);
    let anonymous = Client::new(&server.base, None);
    let (status, _) = anonymous.send(Method::GET, "/readyz", None).await;
    assert_eq!(status, StatusCode::OK);

    // Dropping the database closes the server's connections and refuses new ones.
    let url = database.url();
    let name = url.rsplit('/').next().unwrap();
    let mut admin = PgConnection::connect(&env("CODEHUB_TEST_POSTGRES_URL"))
        .await
        .unwrap();
    admin
        .execute(AssertSqlSafe(format!("drop database {name} with (force)")))
        .await
        .unwrap();

    let (status, problem) = anonymous.send(Method::GET, "/readyz", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(problem["detail"], "PostgreSQL did not answer");
    let (status, _) = anonymous.send(Method::GET, "/healthz", None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn serves_a_landed_file_after_a_restart() {
    let database = TestDatabase::new().await;
    let mut first = Server::start(&database);
    let alice = token("alice").await;
    let client = Client::new(&first.base, Some(alice.clone()));
    client.create_repository("acme", "app").await;
    client
        .land_file("acme", "app", "work", "docs/hello.txt", CONTENT)
        .await;
    assert!(first.signal("TERM").success());

    let second = Server::start(&database);
    let client = Client::new(&second.base, Some(alice));
    assert_eq!(
        client.read_file("acme", "app", "docs/hello.txt").await,
        Some(CONTENT.to_owned())
    );
}

/// The test store's endpoint at another host that reaches the same store, as the public endpoint
/// of a store its clients reach by another name.
#[cfg(test)]
fn elsewhere(endpoint: &str) -> String {
    if endpoint.contains("://127.0.0.1") {
        endpoint.replacen("://127.0.0.1", "://localhost", 1)
    } else {
        endpoint.replacen("://localhost", "://127.0.0.1", 1)
    }
}

#[tokio::test]
async fn signs_the_user_apis_grants_for_the_public_endpoint_of_the_object_store() {
    let database = TestDatabase::new().await;
    let endpoint = env("CODEHUB_TEST_S3_ENDPOINT");
    let public = elsewhere(&endpoint);
    assert_ne!(public, endpoint);
    let server = Server::start_with(&database, &[("CODEHUB_S3_PUBLIC_ENDPOINT", &public)]);
    let alice = Client::new(&server.base, Some(token("alice").await));
    alice.create_repository("acme", "app").await;

    // The upload goes through the grant the user API answers, and the read through another.
    alice
        .land_file("acme", "app", "work", "docs/hello.txt", CONTENT)
        .await;
    assert_eq!(
        alice.read_file("acme", "app", "docs/hello.txt").await,
        Some(CONTENT.to_owned())
    );
    let (status, file) = alice
        .send(
            Method::GET,
            "/v1/orgs/acme/repos/app/files/docs/hello.txt",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let url = file["download"]["url"].as_str().unwrap();
    assert!(url.starts_with(&public), "{url}");
    let (status, grant) = alice
        .send(
            Method::POST,
            "/v1/orgs/acme/repos/app/uploads",
            Some(json!({
                "draft": "work",
                "contents": [{"address": format!("sha256:{}", "0".repeat(64)), "size": 1}],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let url = grant["grants"][0]["grant"]["url"].as_str().unwrap();
    assert!(url.starts_with(&public), "{url}");
}
