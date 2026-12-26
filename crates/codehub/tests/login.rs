//! The shipped `codehub` binary as the `login` role (ADR 0108): schema `login`, which `migrate`
//! applies only where the login module is configured and the role waits for, the provider and the
//! pages it serves on its own address, and `all` serving them on the login module's, against the
//! services the checks run (`dev/test.env`).

#[cfg(test)]
pub mod common;

use std::path::PathBuf;
use std::process::Command;

use aws_lc_rs::digest::{SHA256, digest};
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
    start_with_login("login", database, key, &[])
}

/// The role `role` started on `database` with the login module's settings, a key of its own and
/// `more`.
#[cfg(test)]
fn start_with_login(
    role: &str,
    database: &TestDatabase,
    key: &std::path::Path,
    more: &[(&str, &str)],
) -> Server {
    let url = database.url();
    let key = key.to_str().unwrap();
    let mut settings = vec![
        ("CODEHUB_LOGIN_LISTEN", "127.0.0.1:0"),
        ("CODEHUB_LOGIN_ISSUER", ISSUER),
        ("CODEHUB_LOGIN_AUDIENCE", "codehub-test"),
        ("CODEHUB_LOGIN_POSTGRES_URL", &url),
        ("CODEHUB_LOGIN_KEY_FILE", key),
        ("CODEHUB_LOGIN_INTROSPECTION_CLIENT_ID", INTROSPECTION.0),
        ("CODEHUB_LOGIN_INTROSPECTION_CLIENT_SECRET", INTROSPECTION.1),
    ];
    settings.extend_from_slice(more);
    Server::start_role(role, database, &settings)
}

/// The recovery code of the admin [`put_admin`] keeps.
const ADMIN_CODE: &str = "ADM1-ADM1-ADM1-ADM1";

/// Keeps an admin called Admin in schema `login` of `database`, with [`ADMIN_CODE`] as their one
/// recovery code, as the operator's command for the first admin will.
#[cfg(test)]
async fn put_admin(database: &TestDatabase) {
    let mut connection = PgConnection::connect(&database.url()).await.unwrap();
    let subject = "01890000-0000-7000-8000-000000000009";
    sqlx::query(
        "insert into login.people (subject, name, admin, created_at) values ($1::uuid, 'Admin', true, 0)",
    )
    .bind(subject)
    .execute(&mut connection)
    .await
    .unwrap();
    sqlx::query("insert into login.recovery_codes (code_hash, subject) values ($1, $2::uuid)")
        .bind(
            digest(&SHA256, ADMIN_CODE.replace('-', "").as_bytes())
                .as_ref()
                .to_vec(),
        )
        .bind(subject)
        .execute(&mut connection)
        .await
        .unwrap();
}

/// The form `form` posted to the page `path` at `base` from the issuer's origin, with the session
/// cookie `session` where given: the answer, not followed where it redirects.
#[cfg(test)]
async fn post_page(base: &str, path: &str, form: &str, session: Option<&str>) -> reqwest::Response {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let mut request = client
        .post(format!("{base}{path}"))
        .header("origin", ISSUER)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form.to_owned());
    if let Some(session) = session {
        request = request.header("cookie", format!("__Host-login-session={session}"));
    }
    request.send().await.unwrap()
}

/// Signs the admin in at `base` with [`ADMIN_CODE`]: the session's token.
#[cfg(test)]
async fn admin_session(base: &str) -> String {
    let signed_in = post_page(
        base,
        "/sign-in/recovery",
        &format!("code={ADMIN_CODE}"),
        None,
    )
    .await;
    assert_eq!(signed_in.status(), StatusCode::SEE_OTHER);
    let cookie = signed_in
        .headers()
        .get("set-cookie")
        .and_then(|value| value.to_str().ok())
        .unwrap()
        .to_owned();
    cookie
        .strip_prefix("__Host-login-session=")
        .and_then(|rest| rest.split(';').next())
        .unwrap()
        .to_owned()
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

#[tokio::test]
async fn the_login_role_signs_a_person_in_on_its_pages_who_approves_a_device() {
    let database = TestDatabase::new().await;
    migrate(&database, true);
    put_admin(&database).await;
    let key = key_file();
    // Every line at debug, so that a page's request would be logged if anything logged it.
    let server = start_with_login("login", &database, &key, &[("CODEHUB_LOG", "debug")]);
    let session = admin_session(&server.base).await;

    let (status, started) =
        post(&server, "/oauth/device_authorization", "client_id=ch", None).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let user_code = started["user_code"].as_str().unwrap();
    // A link carrying an invitation's token or a user code leaves neither in the log.
    let token = "kept-out-of-the-log-0123456789abcdefghijklmnopq";
    let (status, _) = get(&server, &format!("/invitation?token={token}")).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = get(&server, &format!("/device?user_code={user_code}")).await;
    assert_eq!(status, StatusCode::OK);
    let approved = post_page(
        &server.base,
        "/device",
        &format!("user_code={user_code}&decision=approve"),
        Some(&session),
    )
    .await;
    assert_eq!(approved.status(), StatusCode::OK);
    let (status, issued) = post(
        &server,
        "/oauth/token",
        &format!(
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code\
             &client_id=ch&device_code={}",
            started["device_code"].as_str().unwrap()
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{issued}");
    assert_eq!(issued["token_type"], json!("Bearer"));
    let log = server.stdout_lines();
    assert!(!log.is_empty(), "the role logged nothing to look through");
    assert!(
        log.iter()
            .all(|line| !line.contains(token) && !line.contains(user_code)),
        "{log:?}"
    );
    std::fs::remove_file(key).unwrap();
}

#[tokio::test]
async fn all_serves_the_login_modules_pages_on_the_login_modules_address() {
    let database = TestDatabase::new().await;
    let key = key_file();
    let server = start_with_login("all", &database, &key, &[]);
    let base = (0..4)
        .find_map(|_| {
            server
                .next_stderr_line()
                .strip_prefix("codehub login module listening on ")
                .map(|address| format!("http://{address}"))
        })
        .unwrap();
    put_admin(&database).await;

    // A wrong code is refused as one, so the page read where the request came from.
    let refused = post_page(&base, "/sign-in/recovery", "code=AAAA-AAAA-AAAA-AAAA", None).await;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    // The control: the admin's code signs them in there.
    let session = admin_session(&base).await;
    let account = reqwest::Client::new()
        .get(format!("{base}/account"))
        .header("cookie", format!("__Host-login-session={session}"))
        .send()
        .await
        .unwrap();
    assert_eq!(account.status(), StatusCode::OK);
    assert!(account.text().await.unwrap().contains("Signed in as Admin"));
    std::fs::remove_file(key).unwrap();
}
