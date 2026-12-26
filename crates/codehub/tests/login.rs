//! The shipped `codehub` binary as the `login` role (ADR 0108): schema `login`, which `migrate`
//! applies only where the login module is configured and the role waits for, and the provider it
//! serves on its own address, against the services the checks run (`dev/test.env`).

#[cfg(test)]
pub mod common;

use std::path::PathBuf;
use std::process::Command;

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use common::{Server, TestDatabase};
use reqwest::StatusCode;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};

const BINARY: &str = env!("CARGO_BIN_EXE_codehub");

/// The issuer the tests configure.
const ISSUER: &str = "https://login.example.com";

/// The client the core introspects as, and its secret.
const INTROSPECTION: (&str, &str) = ("codehub-core", "introspection-secret");

/// Runs `codehub migrate` on `database`, with the login module's issuer given where `login` is
/// set, and asserts that it succeeds.
#[cfg(test)]
fn migrate(database: &TestDatabase, login: bool) {
    let mut command = Command::new(BINARY);
    command
        .arg("migrate")
        .env("CODEHUB_POSTGRES_URL", database.url());
    if login {
        command.env("CODEHUB_LOGIN_ISSUER", ISSUER);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Whether `database` holds the table `table`.
#[cfg(test)]
async fn has_table(database: &TestDatabase, table: &str) -> bool {
    let mut connection = PgConnection::connect(&database.url()).await.unwrap();
    let found: Option<String> = sqlx::query_scalar("select to_regclass($1)::text")
        .bind(table)
        .fetch_one(&mut connection)
        .await
        .unwrap();
    found.is_some()
}

/// A freshly generated P-256 key as a PEM PKCS#8 file of its own, for the login module to sign
/// with.
#[cfg(test)]
fn key_file() -> PathBuf {
    let pkcs8 =
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
            .unwrap();
    let body = STANDARD.encode(pkcs8.as_ref());
    let lines: Vec<&str> = body
        .as_bytes()
        .chunks(64)
        .map(|line| std::str::from_utf8(line).unwrap())
        .collect();
    let pem = format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        lines.join("\n")
    );
    let path =
        std::env::temp_dir().join(format!("{}.pem", test_support::unique("codehub-login-key")));
    std::fs::write(&path, pem).unwrap();
    path
}

/// The `login` role started on `database` with a key of its own.
#[cfg(test)]
fn login_role(database: &TestDatabase, key: &std::path::Path) -> Server {
    let url = database.url();
    let key = key.to_str().unwrap();
    Server::start_role(
        "login",
        database,
        &[
            ("CODEHUB_LOGIN_LISTEN", "127.0.0.1:0"),
            ("CODEHUB_LOGIN_ISSUER", ISSUER),
            ("CODEHUB_LOGIN_AUDIENCE", "codehub-test"),
            ("CODEHUB_LOGIN_POSTGRES_URL", &url),
            ("CODEHUB_LOGIN_KEY_FILE", key),
            ("CODEHUB_LOGIN_INTROSPECTION_CLIENT_ID", INTROSPECTION.0),
            ("CODEHUB_LOGIN_INTROSPECTION_CLIENT_SECRET", INTROSPECTION.1),
        ],
    )
}

/// The status and text `GET path` answers on `server`.
#[cfg(test)]
async fn get(server: &Server, path: &str) -> (StatusCode, String) {
    let response = reqwest::get(format!("{}{path}", server.base))
        .await
        .unwrap();
    (response.status(), response.text().await.unwrap())
}

/// The status and JSON the form `form` posted to `path` on `server` answers, with HTTP Basic
/// `credentials` where given.
#[cfg(test)]
async fn post(
    server: &Server,
    path: &str,
    form: &str,
    credentials: Option<(&str, &str)>,
) -> (StatusCode, Value) {
    let mut request = reqwest::Client::new()
        .post(format!("{}{path}", server.base))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form.to_owned());
    if let Some((id, secret)) = credentials {
        request = request.basic_auth(id, Some(secret));
    }
    let response = request.send().await.unwrap();
    let status = response.status();
    (status, response.json().await.unwrap())
}

#[tokio::test]
async fn migrate_creates_schema_login_only_where_the_login_module_is_configured() {
    let database = TestDatabase::new().await;

    migrate(&database, false);
    assert!(has_table(&database, "_sqlx_migrations").await);
    assert!(!has_table(&database, "login.grants").await);

    migrate(&database, true);
    assert!(has_table(&database, "login.grants").await);
    assert!(has_table(&database, "login._sqlx_migrations").await);
}

#[tokio::test]
async fn the_login_role_is_not_ready_until_migrate_brings_schema_login_forward() {
    let database = TestDatabase::new().await;
    let key = key_file();
    let server = login_role(&database, &key);

    assert_eq!(get(&server, "/healthz").await.0, StatusCode::OK);
    assert_eq!(
        get(&server, "/readyz").await,
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "schema login is older than this binary".to_owned()
        )
    );

    // The control: the same process is ready once `migrate` has applied schema `login`.
    migrate(&database, true);
    assert_eq!(get(&server, "/readyz").await.0, StatusCode::OK);
    std::fs::remove_file(key).unwrap();
}

#[tokio::test]
async fn the_login_role_serves_metrics_where_it_listens() {
    let database = TestDatabase::new().await;
    migrate(&database, true);
    let key = key_file();
    let server = login_role(&database, &key);

    let (status, _) = get(&server, "/metrics").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn the_login_role_serves_discovery_its_key_and_the_device_flow() {
    let database = TestDatabase::new().await;
    migrate(&database, true);
    let key = key_file();
    let server = login_role(&database, &key);

    let (status, discovery) = get(&server, "/.well-known/openid-configuration").await;
    assert_eq!(status, StatusCode::OK);
    let discovery: Value = serde_json::from_str(&discovery).unwrap();
    assert_eq!(discovery["issuer"], json!(ISSUER));
    assert_eq!(
        discovery["device_authorization_endpoint"],
        json!(format!("{ISSUER}/oauth/device_authorization"))
    );
    let (status, keys) = get(&server, "/.well-known/jwks.json").await;
    assert_eq!(status, StatusCode::OK);
    let keys: Value = serde_json::from_str(&keys).unwrap();
    assert_eq!(keys["keys"][0]["alg"], json!("ES256"));

    let (status, started) =
        post(&server, "/oauth/device_authorization", "client_id=ch", None).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let device_code = started["device_code"].as_str().unwrap();
    let (status, pending) = post(
        &server,
        "/oauth/token",
        &format!(
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code\
             &client_id=ch&device_code={device_code}"
        ),
        None,
    )
    .await;
    assert_eq!(
        (status, pending),
        (
            StatusCode::BAD_REQUEST,
            json!({ "error": "authorization_pending" })
        )
    );

    let (status, inactive) = post(
        &server,
        "/oauth/introspect",
        "token=not-issued",
        Some(INTROSPECTION),
    )
    .await;
    assert_eq!(
        (status, inactive),
        (StatusCode::OK, json!({ "active": false }))
    );
    let (status, _) = post(
        &server,
        "/oauth/introspect",
        "token=not-issued",
        Some((INTROSPECTION.0, "wrong")),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    std::fs::remove_file(key).unwrap();
}
