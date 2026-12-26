//! zot serving SPIFFE mTLS as the deployment guide configures it (docs/guide/deployment.md, SPIFFE
//! mTLS; ADR 0093, issue #436): with the trust bundle as `http.tls.cacert`, zot also signs a client
//! in by its certificate's CommonName, and the access control of the guide grants that identity
//! nothing, so only codehub's registry token grants an action. The client is codehub's own SPIFFE
//! client, presenting an SVID whose subject holds a CommonName and taking only zot's SPIFFE ID; the
//! tokens are signed by codehub's own signer.
//!
//! The test needs the zot `registry-mtls` that `make e2e` starts with the files it generates.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use adapter_distribution_token::Es256RegistryTokenIssuance;
use app::domain::registry::image::ImageAction;
use app::port::driven::registry::registry_token_issuance::{GrantedEntry, RegistryTokenIssuance};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use spiffe_tls::{Svid, SvidFiles};
use test_support::env;

/// zot's SPIFFE ID, which its SVID names.
#[cfg(test)]
const ZOT: &str = "spiffe://example.org/zot";

/// The repository the test pushes to and deletes from; registry-mtls holds no other.
#[cfg(test)]
const REPOSITORY: &str = "acme/mtls/web";

/// The OCI image manifest's media type.
#[cfg(test)]
const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";

/// The directory of the files `make e2e` generated.
#[cfg(test)]
fn keys() -> PathBuf {
    PathBuf::from(env("CODEHUB_REGISTRY_E2E_DIR"))
}

/// An HTTP client presenting the client's SVID, whose subject holds the CommonName `codehub`, and
/// taking only zot's SVID, chained to the bundle.
#[cfg(test)]
fn client() -> Client {
    let dir = keys();
    let svid: Arc<Svid> = Svid::load(SvidFiles {
        certificate: dir.join("codehub-svid.pem"),
        key: dir.join("codehub-svid-key.pem"),
        bundle: dir.join("spiffe-bundle.pem"),
    })
    .unwrap();
    assert_eq!(svid.id(), "spiffe://example.org/codehub");
    Client::builder()
        .tls_backend_preconfigured(spiffe_tls::client_config(&svid, ZOT).unwrap())
        .https_only(true)
        .build()
        .unwrap()
}

/// A token codehub's signer signs for `granted`, as the registry's token endpoint and the purge
/// sign one.
#[cfg(test)]
async fn token(granted: GrantedEntry) -> String {
    let dir = keys();
    let kid = std::fs::read_to_string(dir.join("registry.kid")).unwrap();
    let signer = jwt_signer::FileSigner::new(
        &std::fs::read(dir.join("registry.pem")).unwrap(),
        Some(&kid),
    )
    .unwrap();
    let issuance =
        Es256RegistryTokenIssuance::new(Arc::new(signer), env("CODEHUB_TEST_REGISTRY_ISSUER"));
    let now = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap();
    issuance
        .issue(
            "registry-mtls",
            &env("CODEHUB_TEST_REGISTRY_SERVICE"),
            &[granted],
            now,
            now + 300,
        )
        .await
        .unwrap()
        .token
}

/// The grant of `actions` on the repository `name`; the empty name is the catalogue's scope.
#[cfg(test)]
fn grant(name: &str, actions: &[ImageAction]) -> GrantedEntry {
    GrantedEntry {
        kind: "repository".to_owned(),
        name: name.to_owned(),
        actions: actions.to_vec(),
    }
}

/// The digest of `body`, as the registry names a blob or a manifest.
#[cfg(test)]
fn digest_of(body: &[u8]) -> String {
    let hex: String = Sha256::digest(body)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256:{hex}")
}

/// registry-mtls's answer to `method` on `path`, sent by `client` with the bearer `token` where
/// one is given, and `body` as `content_type`.
#[cfg(test)]
async fn call(
    client: &Client,
    method: Method,
    path: &str,
    token: Option<&str>,
    content_type: &str,
    body: Vec<u8>,
) -> StatusCode {
    let url = env("CODEHUB_TEST_REGISTRY_MTLS_URL");
    let mut request = client
        .request(method, format!("{url}{path}"))
        .header("accept", content_type)
        .header("content-type", content_type)
        .body(body);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    request.send().await.unwrap().status()
}

/// The upload of the blob `body` in one request, answered 201 where it is stored.
#[cfg(test)]
async fn upload(client: &Client, token: Option<&str>, body: &[u8]) -> StatusCode {
    let path = format!("/v2/{REPOSITORY}/blobs/uploads/?digest={}", digest_of(body));
    call(
        client,
        Method::POST,
        &path,
        token,
        "application/octet-stream",
        body.to_vec(),
    )
    .await
}

/// `method` on the manifest `reference` of the repository, sending `body`.
#[cfg(test)]
async fn manifest(
    client: &Client,
    method: Method,
    reference: &str,
    token: Option<&str>,
    body: Vec<u8>,
) -> StatusCode {
    let path = format!("/v2/{REPOSITORY}/manifests/{reference}");
    call(client, method, &path, token, OCI_MANIFEST, body).await
}

#[tokio::test]
async fn registry_mtls_grants_nothing_to_an_svid_without_a_token_and_what_the_token_grants_with_one()
 {
    let client = client();
    let pushing = token(grant(REPOSITORY, &[ImageAction::Pull, ImageAction::Push])).await;
    let config = b"{}".to_vec();
    let layer = b"registry-mtls".to_vec();
    let body = |layer: &[u8]| {
        serde_json::to_vec(&json!({
            "schemaVersion": 2,
            "mediaType": OCI_MANIFEST,
            "config": {
                "mediaType": "application/vnd.oci.image.config.v1+json",
                "digest": digest_of(&config),
                "size": config.len(),
            },
            "layers": [{
                "mediaType": "application/vnd.oci.image.layer.v1.tar",
                "digest": digest_of(layer),
                "size": layer.len(),
            }],
        }))
        .unwrap()
    };
    let stored = body(&layer);
    let digest = digest_of(&stored);

    // The setup, and the control of the refusals below: the same SVID with a token pushes.
    assert_eq!(
        upload(&client, Some(&pushing), &config).await,
        StatusCode::CREATED
    );
    assert_eq!(
        upload(&client, Some(&pushing), &layer).await,
        StatusCode::CREATED
    );
    assert_eq!(
        manifest(
            &client,
            Method::PUT,
            "latest",
            Some(&pushing),
            stored.clone()
        )
        .await,
        StatusCode::CREATED
    );
    assert_eq!(
        manifest(&client, Method::GET, &digest, Some(&pushing), Vec::new()).await,
        StatusCode::OK
    );

    // The SVID alone writes nothing and deletes nothing: its CommonName is an identity zot's access
    // control grants nothing.
    let other = b"pushed by the SVID alone".to_vec();
    let uploaded = upload(&client, None, &other).await;
    let put = manifest(&client, Method::PUT, "svid", None, body(&other)).await;
    let deleted = manifest(&client, Method::DELETE, &digest, None, Vec::new()).await;
    eprintln!("the SVID alone: blob {uploaded}; manifest PUT {put}; DELETE {deleted}");
    assert_eq!(uploaded, StatusCode::FORBIDDEN);
    assert_eq!(put, StatusCode::FORBIDDEN);
    assert_eq!(deleted, StatusCode::FORBIDDEN);
    assert_eq!(
        manifest(&client, Method::GET, &digest, Some(&pushing), Vec::new()).await,
        StatusCode::OK,
        "the manifest the SVID alone was refused to delete"
    );

    // With the purge's tokens the same SVID reads the catalogue and deletes.
    let catalogue = token(grant("", &[ImageAction::Pull])).await;
    let response = client
        .get(format!(
            "{}/v2/_catalog",
            env("CODEHUB_TEST_REGISTRY_MTLS_URL")
        ))
        .bearer_auth(&catalogue)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let listed: Value = response.json().await.unwrap_or(Value::Null);
    eprintln!("the catalogue with a token: {status} {listed}");
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["repositories"], json!([REPOSITORY]));

    let removal = token(grant(REPOSITORY, &[ImageAction::Delete])).await;
    assert_eq!(
        manifest(&client, Method::DELETE, &digest, Some(&removal), Vec::new()).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        manifest(&client, Method::GET, &digest, Some(&pushing), Vec::new()).await,
        StatusCode::NOT_FOUND
    );
}
