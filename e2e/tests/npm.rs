//! The organisations' npm registries (ADR 0109) driven by the real npm client against the built
//! `codehub`: `npm publish` with the `repository` field as a string and as an object, a version
//! published again, a name another repository holds, a publication with no `repository`, and
//! `npm install` of what was published, by a caller who may read it and by one who may not.
//!
//! The test needs `npm` (and `node`) on the `PATH`, as the CI runner has them.

#[cfg(test)]
pub mod common;

use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use common::{Server, TestDatabase, TokenUser, env, keycloak_token, principal_id, unique};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, PgConnection};

/// A port no process listens on now, for the server to listen on and name as its public URL.
#[cfg(test)]
fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// A directory of its own under the target's temporary directory.
#[cfg(test)]
fn directory(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(unique(name));
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// The npm settings of a caller presenting `token` to the registry of `acme` at `base`.
#[cfg(test)]
fn npmrc(base: &str, token: &str) -> PathBuf {
    let registry = format!("{base}/v1/npm/acme/");
    let without_scheme = registry.strip_prefix("http:").unwrap();
    let path = directory("npmrc").join(".npmrc");
    std::fs::write(
        &path,
        format!("@acme:registry={registry}\n{without_scheme}:_authToken={token}\n"),
    )
    .unwrap();
    path
}

/// Runs `npm` with `arguments` in `dir`, with the settings `npmrc` and a cache of its own.
#[cfg(test)]
async fn npm(dir: &Path, npmrc: &Path, arguments: &[&str]) -> Output {
    let cache = directory("npm-cache");
    tokio::process::Command::new("npm")
        .args(arguments)
        .current_dir(dir)
        .env("npm_config_userconfig", npmrc)
        .env("npm_config_cache", cache)
        .env("npm_config_update_notifier", "false")
        .env("npm_config_audit", "false")
        .env("npm_config_fund", "false")
        .output()
        .await
        .unwrap_or_else(|error| panic!("npm could not be run; put it on the PATH: {error}"))
}

/// What `npm` printed, both streams.
#[cfg(test)]
fn printed(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// A package directory holding `@acme/kit` at `version`, its `repository` as given, whose
/// `index.js` exports `says`.
#[cfg(test)]
fn package(version: &str, repository: Option<Value>, says: &str) -> PathBuf {
    let dir = directory("kit");
    let mut manifest = json!({ "name": "@acme/kit", "version": version, "main": "index.js" });
    if let (Some(repository), Some(fields)) = (repository, manifest.as_object_mut()) {
        fields.insert("repository".to_owned(), repository);
    }
    std::fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
    std::fs::write(
        dir.join("index.js"),
        format!("module.exports = {};\n", json!(says)),
    )
    .unwrap();
    dir
}

/// What `require("@acme/kit")` gives in `dir`.
#[cfg(test)]
async fn required(dir: &Path) -> String {
    let output = tokio::process::Command::new("node")
        .args(["-e", "process.stdout.write(require('@acme/kit'))"])
        .current_dir(dir)
        .output()
        .await
        .unwrap();
    assert!(output.status.success(), "{}", printed(&output));
    String::from_utf8(output.stdout).unwrap()
}

#[tokio::test]
async fn npm_publishes_and_installs_and_is_refused_what_the_registry_refuses() {
    let port = free_port();
    let base = format!("http://127.0.0.1:{port}");
    let database = TestDatabase::new().await;
    let server = Server::start_with(
        &database,
        vec![
            ("CODEHUB_OIDC_ISSUER", env("CODEHUB_TEST_KEYCLOAK_ISSUER")),
            (
                "CODEHUB_OIDC_AUDIENCE",
                env("CODEHUB_TEST_KEYCLOAK_AUDIENCE"),
            ),
            ("CODEHUB_LISTEN", format!("127.0.0.1:{port}")),
            ("CODEHUB_PUBLIC_URL", base.clone()),
        ],
    );
    // The tests share one bucket, keyed by repository id: this test's ids are ones no other
    // test's database gives out.
    let mut connection = PgConnection::connect(&database.url()).await.unwrap();
    let first = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let first = i64::try_from(first.as_micros()).unwrap();
    let restart = format!("alter table repositories alter column id restart with {first}");
    sqlx::query(AssertSqlSafe(restart))
        .execute(&mut connection)
        .await
        .unwrap();
    let alice = TokenUser::new(&server, "TEST", "alice").await;
    alice.ok(&["org", "create", "acme"]).await;
    alice.ok(&["repo", "create", "acme/app"]).await;
    alice.ok(&["repo", "create", "acme/web"]).await;
    let bob = keycloak_token("TEST", "bob").await;
    // Bob is known to the server, and holds no grant.
    principal_id(&server.base, &bob).await;
    let (as_alice, as_bob) = (npmrc(&base, &alice.token()), npmrc(&base, &bob));

    // Step 1: the repository as a string, then as npm's object with `git+` and `.git`.
    let string_form = npm(
        &package("1.0.0", Some(json!(format!("{base}/acme/app"))), "kit one"),
        &as_alice,
        &["publish"],
    )
    .await;
    assert!(string_form.status.success(), "{}", printed(&string_form));
    let object_form = package(
        "1.1.0",
        Some(json!({ "type": "git", "url": format!("git+{base}/acme/app.git") })),
        "kit two",
    );
    let published = npm(&object_form, &as_alice, &["publish"]).await;
    assert!(published.status.success(), "{}", printed(&published));

    // Step 2: the same version again is refused. npm itself may refuse it before it sends, so
    // the server's 409 is read from a publication sent as npm sends one.
    let again = npm(&object_form, &as_alice, &["publish"]).await;
    assert!(!again.status.success(), "{}", printed(&again));
    let tarball = b"kit two, again".to_vec();
    let digest = <sha2::Sha512 as sha2::Digest>::digest(&tarball);
    let sent = reqwest::Client::new()
        .put(format!("{base}/v1/npm/acme/@acme%2fkit"))
        .bearer_auth(alice.token())
        .json(&json!({
            "_id": "@acme/kit",
            "name": "@acme/kit",
            "dist-tags": { "latest": "1.1.0" },
            "versions": {
                "1.1.0": {
                    "name": "@acme/kit",
                    "version": "1.1.0",
                    "repository": format!("{base}/acme/app"),
                    "dist": { "integrity": format!("sha512-{}", STANDARD.encode(digest)) },
                },
            },
            "_attachments": {
                "@acme/kit-1.1.0.tgz": {
                    "content_type": "application/octet-stream",
                    "data": STANDARD.encode(&tarball),
                    "length": tarball.len(),
                },
            },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(sent.status(), reqwest::StatusCode::CONFLICT);

    // Step 3: another repository of the organisation may not publish the name.
    let elsewhere = npm(
        &package("1.2.0", Some(json!(format!("{base}/acme/web"))), "web"),
        &as_alice,
        &["publish"],
    )
    .await;
    assert!(!elsewhere.status.success());
    let said = printed(&elsewhere);
    assert!(said.contains("E403") && said.contains("acme/app"), "{said}");

    // Step 4: a publication without `repository` is refused, saying what to set.
    let without = npm(&package("1.3.0", None, "none"), &as_alice, &["publish"]).await;
    assert!(!without.status.success());
    let said = printed(&without);
    assert!(
        said.contains("E400") && said.contains(&format!("{base}/<organisation>/<repository>")),
        "{said}"
    );

    // Step 5: what was published installs, the latest and a version named.
    let consumer = directory("consumer");
    std::fs::write(
        consumer.join("package.json"),
        json!({ "name": "consumer", "version": "0.0.0" }).to_string(),
    )
    .unwrap();
    let installed = npm(&consumer, &as_alice, &["install", "@acme/kit"]).await;
    assert!(installed.status.success(), "{}", printed(&installed));
    assert_eq!(required(&consumer).await, "kit two");
    let pinned = npm(&consumer, &as_alice, &["install", "@acme/kit@1.0.0"]).await;
    assert!(pinned.status.success(), "{}", printed(&pinned));
    assert_eq!(required(&consumer).await, "kit one");

    // Step 6: bob, who may not read acme/app, finds no such package.
    let hidden = directory("hidden");
    std::fs::write(
        hidden.join("package.json"),
        json!({ "name": "hidden", "version": "0.0.0" }).to_string(),
    )
    .unwrap();
    let refused = npm(&hidden, &as_bob, &["install", "@acme/kit"]).await;
    assert!(!refused.status.success());
    assert!(printed(&refused).contains("E404"), "{}", printed(&refused));
}
