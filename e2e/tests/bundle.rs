//! A layout `codehub bundle export` writes, read by an OCI tool that is not codehub's: `oras`, the
//! service of the profile `oci-tool` of `compose.yaml` (ADR 0071).

#[cfg(test)]
pub mod common;

use std::path::{Path, PathBuf};

use common::{Server, TestDatabase, User, binary, env, unique};
use serde_json::Value;

const ARTIFACT_TYPE: &str = "application/vnd.garamsh.codehub.bundle.v1";
const CONFIG_TYPE: &str = "application/vnd.garamsh.codehub.bundle.config.v1+json";
const LAYER_TYPE: &str = "application/vnd.garamsh.codehub.bundle.layer.v1.tar+zstd";

/// Runs `command` and returns what it printed.
///
/// # Panics
///
/// Panics, with what it wrote to standard error, if it does not exit with 0.
#[cfg(test)]
async fn output(command: &mut tokio::process::Command) -> String {
    let output = command.output().await.unwrap();
    assert!(
        output.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// Exports `repository` of `database` into the directory `to` with the built `codehub`.
#[cfg(test)]
async fn export(database: &TestDatabase, organisation: &str, repository: &str, to: &Path) {
    output(
        tokio::process::Command::new(binary("codehub"))
            .args(["bundle", "export", "--organisation", organisation])
            .args(["--repository", repository, "--to"])
            .arg(to)
            .env("CODEHUB_POSTGRES_URL", database.url())
            .env("CODEHUB_S3_ENDPOINT", env("CODEHUB_TEST_S3_ENDPOINT"))
            .env("CODEHUB_S3_REGION", env("CODEHUB_TEST_S3_REGION"))
            .env("CODEHUB_S3_BUCKET", env("CODEHUB_TEST_S3_BUCKET"))
            .env("CODEHUB_S3_ACCESS_KEY", env("CODEHUB_TEST_S3_ACCESS_KEY"))
            .env("CODEHUB_S3_SECRET_KEY", env("CODEHUB_TEST_S3_SECRET_KEY")),
    )
    .await;
}

/// Runs `oras` with `arguments`, the layout directory `layout` mounted read-only at `/layout`.
#[cfg(test)]
async fn oras(layout: &Path, arguments: &[&str]) -> String {
    let mount = format!("{}:/layout:ro", layout.display());
    output(
        tokio::process::Command::new("docker")
            .args(["compose", "--env-file"])
            .arg(env("CODEHUB_E2E_COMPOSE_ENV"))
            .arg("-f")
            .arg(env("CODEHUB_E2E_COMPOSE"))
            .args(["run", "--rm", "--no-deps", "-T", "--volume", &mount, "oras"])
            .args(arguments),
    )
    .await
}

#[tokio::test]
async fn an_outside_oci_tool_reads_an_exported_layout() {
    let database = TestDatabase::new().await;
    let server = Server::start(&database);
    let alice = User::new("alice");
    alice.login(&server).await;
    let org = unique("org");
    alice.create_repository(&org, "app").await;
    alice.stage("work", "docs/a.txt", "one\n").await;
    alice.ok(&["land", "-m", "one", "--draft", "work"]).await;
    let layout = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(unique("bundle-layout"));
    export(&database, &org, "app", &layout).await;

    let tags = oras(&layout, &["repo", "tags", "--oci-layout", "/layout"]).await;
    let tags: Vec<&str> = tags.lines().collect();
    assert_eq!(tags.len(), 1, "{tags:?}");
    assert!(tags[0].starts_with("export-"), "{tags:?}");
    let reference = format!("/layout:{}", tags[0]);

    let manifest = oras(&layout, &["manifest", "fetch", "--oci-layout", &reference]).await;
    let manifest: Value = serde_json::from_str(&manifest).unwrap();
    assert_eq!(manifest["artifactType"], ARTIFACT_TYPE);
    assert_eq!(manifest["config"]["mediaType"], CONFIG_TYPE);
    let layers = manifest["layers"].as_array().unwrap();
    assert!(!layers.is_empty());
    assert!(layers.iter().all(|layer| layer["mediaType"] == LAYER_TYPE));

    let config = oras(
        &layout,
        &["manifest", "fetch-config", "--oci-layout", &reference],
    )
    .await;
    serde_json::from_str::<Value>(&config).unwrap();

    // A copy reads every blob the manifest names and checks it against its digest and size.
    oras(
        &layout,
        &[
            "copy",
            "--from-oci-layout",
            &reference,
            "--to-oci-layout",
            "/tmp/copy:copied",
        ],
    )
    .await;
}
