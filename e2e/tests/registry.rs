//! The image registry (zot, the `registry` profile of `compose.yaml`) accepting the tokens the
//! built `codehub` signs as they stand (ADR 0053, ADR 0097), driven by a real OCI client: a push
//! and a pull with a codehub token as the Basic password, what a missing grant, a missing token, an
//! unknown repository and the catalogue are answered, a deletion, zot started again over the same
//! bucket, Docker's schema2 manifests and manifest lists pushed and pulled, and a purge that leaves
//! nothing of the old images, OCI or Docker, to a new repository of the same name, by tag or by
//! digest, and zot's log without the address a proxy forwarded a request for.
//!
//! These tests need the registry that `make e2e` starts and stops with the keys it generates. They
//! share the registry's one token realm, the port `codehub` listens on, so all of it is
//! one test that runs its steps in order.

#[cfg(test)]
pub mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::{Server, TestDatabase, TokenUser, env, keycloak_token, principal_id};
use oci_client::client::{ClientConfig, ClientProtocol, Config, ImageLayer};
use oci_client::errors::OciDistributionError;
use oci_client::manifest::IMAGE_LAYER_MEDIA_TYPE;
use oci_client::secrets::RegistryAuth;
use oci_client::{Client, Reference};
use rcgen::{KeyPair, PKCS_ECDSA_P256_SHA256};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, Connection, PgConnection};

/// A person of Keycloak and the token codehub accepts for them: the principal id a grant names,
/// and the token a registry client presents as the Basic password.
#[cfg(test)]
struct Person {
    principal: String,
    token: String,
}

#[cfg(test)]
impl Person {
    async fn new(server: &Server, user: &str) -> Self {
        let token = keycloak_token("TEST", user).await;
        Self {
            principal: principal_id(&server.base, &token).await,
            token,
        }
    }

    /// The credentials of a registry client: the user name is ignored, the password is the token.
    fn auth(&self) -> RegistryAuth {
        RegistryAuth::Basic("codehub".to_owned(), self.token.clone())
    }
}

/// The claims of the JWT `token`, whose signature is not checked: a test reads what it was given.
#[cfg(test)]
fn claims(token: &str) -> Value {
    let payload = token.split('.').nth(1).unwrap();
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap()
}

/// A client of the registry over plain HTTP, which is how the check registry listens.
#[cfg(test)]
fn client() -> Client {
    Client::new(ClientConfig {
        protocol: ClientProtocol::Http,
        ..ClientConfig::default()
    })
}

/// The image `web:latest` of the repository `org/repo` (a repository of codehub is `org/repo`, and
/// the registry's repository `org/repo/web`).
#[cfg(test)]
fn image(repository: &str) -> Reference {
    let host = env("CODEHUB_TEST_REGISTRY_URL");
    let host = host.strip_prefix("http://").unwrap();
    format!("{host}/{repository}/web:latest").parse().unwrap()
}

/// The layer of the small image every push carries.
#[cfg(test)]
const LAYER: &[u8] = b"a layer of the e2e image\n";

#[cfg(test)]
async fn push(
    person: &Person,
    repository: &str,
) -> Result<(), oci_client::errors::OciDistributionError> {
    let layers = [ImageLayer::new(
        LAYER,
        IMAGE_LAYER_MEDIA_TYPE.to_owned(),
        None,
    )];
    let config = Config::oci_v1(b"{}".to_vec(), None);
    client()
        .push(&image(repository), &layers, config, &person.auth(), None)
        .await
        .map(|_| ())
}

#[cfg(test)]
async fn pull(
    person: &Person,
    repository: &str,
) -> Result<Vec<u8>, oci_client::errors::OciDistributionError> {
    let data = client()
        .pull(
            &image(repository),
            &person.auth(),
            vec![IMAGE_LAYER_MEDIA_TYPE],
        )
        .await?;
    Ok(data.layers[0].data.to_vec())
}

/// The token codehub gives `person` for `scope`, asked at the realm as the registry's client does.
#[cfg(test)]
async fn token_for(server: &Server, person: &Person, scope: &str) -> String {
    let response = reqwest::Client::new()
        .get(format!("{}/v1/registry/token", server.base))
        .query(&[
            ("service", env("CODEHUB_TEST_REGISTRY_SERVICE").as_str()),
            ("scope", scope),
        ])
        .basic_auth("codehub", Some(&person.token))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    body["token"].as_str().unwrap().to_owned()
}

/// The `access` claim of the token codehub gives `person` for `scope`.
#[cfg(test)]
async fn granted(server: &Server, person: &Person, scope: &str) -> Value {
    claims(&token_for(server, person, scope).await)["access"].clone()
}

/// Whether the registry refused the client for want of a grant: its 401 on a push, and the
/// client's own unauthorised on a pull. Any other failure is not a refusal.
#[cfg(test)]
fn is_denied<T>(result: &Result<T, OciDistributionError>) -> bool {
    matches!(
        result,
        Err(OciDistributionError::UnauthorizedError { .. }
            | OciDistributionError::ServerError { code: 401, .. })
    )
}

/// Waits until the registry answers its readiness probe with 200. `up --wait` returns once a
/// container has started, as zot's has no healthcheck, and until zot listens Docker's port forward
/// resets the connections it accepts.
///
/// # Panics
///
/// Panics, with the last answer or error, if the registry is not ready within 30 seconds.
#[cfg(test)]
async fn until_ready() {
    let url = format!("{}/readyz", env("CODEHUB_TEST_REGISTRY_URL"));
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let last = match client.get(&url).send().await {
            Ok(response) if response.status() == StatusCode::OK => return,
            Ok(response) => format!("answered {}", response.status()),
            Err(error) => format!("{error:?}"),
        };
        assert!(
            Instant::now() < deadline,
            "the registry was not ready at {url}: {last}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// `token` with its signature made by a key the registry does not trust: the header and claims
/// of `token` signed again with a P-256 key generated here.
#[cfg(test)]
fn signed_by_a_stranger(token: &str) -> String {
    let (signed, _) = token.rsplit_once('.').unwrap();
    let stranger = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &stranger.serialize_der())
        .unwrap();
    let signature = key.sign(&SystemRandom::new(), signed.as_bytes()).unwrap();
    format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref()))
}

/// The status of the registry's tag list of `repository` presented with the bearer `token`.
#[cfg(test)]
async fn tags_with(token: &str, repository: &str) -> StatusCode {
    let host = env("CODEHUB_TEST_REGISTRY_URL");
    reqwest::Client::new()
        .get(format!("{host}/v2/{repository}/web/tags/list"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .status()
}

/// The registry's answer to `method` on the manifest `reference` of `acme/app/web` presented with
/// the bearer `token`.
#[cfg(test)]
async fn manifest(token: &str, method: Method, reference: &str) -> reqwest::Response {
    manifest_with(token, method, reference, Vec::new()).await
}

/// The manifest `body` of `acme/app/web` stored by its own digest alone, with no tag, as the
/// holder of the bearer `token` pushes it; answers the digest.
#[cfg(test)]
async fn push_by_digest(token: &str, body: Vec<u8>) -> String {
    let digest = digest_of(&body);
    let stored = manifest_with(token, Method::PUT, &digest, body).await;
    assert_eq!(stored.status(), StatusCode::CREATED);
    digest
}

/// [`manifest`] sending `body`, as an OCI image manifest.
#[cfg(test)]
async fn manifest_with(
    token: &str,
    method: Method,
    reference: &str,
    body: Vec<u8>,
) -> reqwest::Response {
    manifest_as(token, method, reference, OCI_MANIFEST, body).await
}

/// The OCI image manifest's media type.
#[cfg(test)]
const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";

/// Docker's schema2 image manifest, as `docker push` sends it.
#[cfg(test)]
const DOCKER_MANIFEST: &str = "application/vnd.docker.distribution.manifest.v2+json";

/// Docker's schema2 manifest list, its index of platforms.
#[cfg(test)]
const DOCKER_LIST: &str = "application/vnd.docker.distribution.manifest.list.v2+json";

/// [`manifest`] accepting and sending `body` as `media_type`.
#[cfg(test)]
async fn manifest_as(
    token: &str,
    method: Method,
    reference: &str,
    media_type: &str,
    body: Vec<u8>,
) -> reqwest::Response {
    let host = env("CODEHUB_TEST_REGISTRY_URL");
    reqwest::Client::new()
        .request(
            method,
            format!("{host}/v2/acme/app/web/manifests/{reference}"),
        )
        .header("accept", media_type)
        .header("content-type", media_type)
        .bearer_auth(token)
        .body(body)
        .send()
        .await
        .unwrap()
}

/// The digest of `body`, as the registry names a manifest.
#[cfg(test)]
fn digest_of(body: &[u8]) -> String {
    let hex: String = Sha256::digest(body)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256:{hex}")
}

/// The bytes of the blob `digest` of `acme/app/web`, read with the bearer `token`.
#[cfg(test)]
async fn blob(token: &str, digest: &str) -> Vec<u8> {
    let host = env("CODEHUB_TEST_REGISTRY_URL");
    let response = reqwest::Client::new()
        .get(format!("{host}/v2/acme/app/web/blobs/{digest}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "blob {digest}");
    response.bytes().await.unwrap().to_vec()
}

/// Marks the test bucket as the installation `database` records, as an operator would: the mark
/// another test's installation left is taken away first, and `codehub bucket claim` marks the
/// bucket, which holds the other tests' objects. The purge deletes nothing from the bucket of
/// another installation (issue #468).
#[cfg(test)]
async fn claim_the_bucket(database: &TestDatabase) {
    let bucket = rusty_s3::Bucket::new(
        env("CODEHUB_TEST_S3_ENDPOINT").parse().unwrap(),
        rusty_s3::UrlStyle::Path,
        env("CODEHUB_TEST_S3_BUCKET"),
        env("CODEHUB_TEST_S3_REGION"),
    )
    .unwrap();
    let credentials = rusty_s3::Credentials::new(
        env("CODEHUB_TEST_S3_ACCESS_KEY"),
        env("CODEHUB_TEST_S3_SECRET_KEY"),
    );
    let url = rusty_s3::S3Action::sign(
        &bucket.delete_object(Some(&credentials), adapter_s3::MARK),
        Duration::from_secs(60),
    );
    let erased = reqwest::Client::new().delete(url).send().await.unwrap();
    assert!(erased.status().is_success(), "{}", erased.status());
    let claimed = tokio::process::Command::new(common::binary("codehub"))
        .args(["bucket", "claim"])
        .env("CODEHUB_POSTGRES_URL", database.url())
        .env("CODEHUB_S3_ENDPOINT", env("CODEHUB_TEST_S3_ENDPOINT"))
        .env("CODEHUB_S3_REGION", env("CODEHUB_TEST_S3_REGION"))
        .env("CODEHUB_S3_BUCKET", env("CODEHUB_TEST_S3_BUCKET"))
        .env("CODEHUB_S3_ACCESS_KEY", env("CODEHUB_TEST_S3_ACCESS_KEY"))
        .env("CODEHUB_S3_SECRET_KEY", env("CODEHUB_TEST_S3_SECRET_KEY"))
        .output()
        .await
        .unwrap();
    assert!(
        claimed.status.success(),
        "{}",
        String::from_utf8_lossy(&claimed.stderr)
    );
}

#[tokio::test]
async fn registry_accepts_what_codehub_grants_and_refuses_the_rest() {
    let keys = PathBuf::from(env("CODEHUB_REGISTRY_E2E_DIR"));
    let database = TestDatabase::new().await;
    let server = Server::start_registry(&database, &keys);
    let mut connection = PgConnection::connect(&database.url()).await.unwrap();
    // The tests share one bucket, keyed by repository id, and step 9 removes a repository's
    // objects: its ids are ones no other test's database gives out.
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
    alice.ok(&["repo", "create", "acme/pushonly"]).await;
    let (bob, carol) = (
        Person::new(&server, "bob").await,
        Person::new(&server, "carol").await,
    );
    let grant = |repository: &'static str, person: &Person, flags: &'static [&'static str]| {
        let (alice, principal) = (&alice, person.principal.clone());
        async move {
            alice.ok(&["use", repository]).await;
            let mut arguments = vec!["member", "add", &principal];
            arguments.extend(flags);
            alice.ok(&arguments).await;
        }
    };
    // Bob may pull and push acme/app and acme/pushonly. Carol may only pull acme/app, and may only
    // push acme/pushonly.
    grant("acme/app", &bob, &["--image-pull", "--image-push"]).await;
    grant("acme/app", &carol, &["--image-pull"]).await;
    grant("acme/pushonly", &bob, &["--image-pull", "--image-push"]).await;
    grant("acme/pushonly", &carol, &["--image-push"]).await;

    // Step 1: bob pushes a small image with his codehub token as the Basic password and pulls it
    // back.
    let pushed = push(&bob, "acme/app").await;
    let pulled = pull(&bob, "acme/app").await;
    eprintln!(
        "step 1: push {pushed:?}; pull {:?}",
        pulled.as_ref().map(Vec::len)
    );
    pushed.unwrap();
    assert_eq!(pulled.unwrap(), LAYER);

    // Step 2: carol holds image_pull and not image_push, and is refused a push. The control: the
    // same carol pulls what bob pushed.
    let refused = push(&carol, "acme/app").await;
    eprintln!("step 2: carol's push {refused:?}");
    assert!(is_denied(&refused));
    assert_eq!(pull(&carol, "acme/app").await.unwrap(), LAYER);

    // Step 3: carol holds image_push and not image_pull on acme/pushonly. The controls: bob, who
    // holds both, pushes it, and a holder of image_pull can pull what he pushed. Carol is then
    // refused the pull, and her push goes through on her token's push alone: zot asks each request
    // for its own action, and a push sends no read.
    push(&bob, "acme/pushonly").await.unwrap();
    assert_eq!(pull(&bob, "acme/pushonly").await.unwrap(), LAYER);
    let refused_pull = pull(&carol, "acme/pushonly").await;
    let pushed = push(&carol, "acme/pushonly").await;
    let push_only = granted(&server, &carol, "repository:acme/pushonly/web:pull,push").await;
    eprintln!(
        "step 3: carol's pull of acme/pushonly {:?}; her push {pushed:?}; her token grants {push_only}",
        refused_pull.as_ref().map(Vec::len)
    );
    assert!(is_denied(&refused_pull));
    pushed.unwrap();
    assert_eq!(
        push_only,
        json!([{"type": "repository", "name": "acme/pushonly/web", "actions": ["push"]}])
    );

    // Step 4: a request with no token is refused. The control: the registry answers the same
    // request with the token as the registry's client presents it.
    let host = env("CODEHUB_TEST_REGISTRY_URL");
    let anonymous = reqwest::Client::new()
        .get(format!("{host}/v2/acme/app/web/tags/list"))
        .send()
        .await
        .unwrap();
    let challenge = anonymous.headers()["www-authenticate"]
        .to_str()
        .unwrap()
        .to_owned();
    eprintln!("step 4: no token {} with {challenge}", anonymous.status());
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    assert!(challenge.starts_with("Bearer realm="));
    let anonymous = client()
        .pull(
            &image("acme/app"),
            &RegistryAuth::Anonymous,
            vec![IMAGE_LAYER_MEDIA_TYPE],
        )
        .await;
    assert!(anonymous.is_err());

    // Step 5: a scope on a repository codehub does not hold is answered as a denied one is: the
    // token grants no action in either case (carol holds image_pull and not image_push on acme/app), and the registry refuses the push in both.
    let unknown = granted(&server, &bob, "repository:acme/nothing/web:pull,push").await;
    let denied = granted(&server, &carol, "repository:acme/app/web:push").await;
    eprintln!("step 5: unknown repository grants {unknown}; denied scope grants {denied}");
    assert_eq!(
        unknown,
        json!([{"type": "repository", "name": "acme/nothing/web", "actions": []}])
    );
    assert_eq!(
        denied,
        json!([{"type": "repository", "name": "acme/app/web", "actions": []}])
    );
    let missing = push(&bob, "acme/nothing").await;
    eprintln!("step 5: bob's push to an unknown repository {missing:?}");
    assert!(is_denied(&missing));

    // Step 6: a token signed by a key the registry's JWKS does not hold is refused. The control:
    // the token as codehub signed it is accepted for the same request. The catalogue is refused
    // too: codehub grants no scope of it, and zot asks it for a repository scope with no name.
    let token = token_for(&server, &bob, "repository:acme/app/web:pull").await;
    let accepted = tags_with(&token, "acme/app").await;
    let stranger = tags_with(&signed_by_a_stranger(&token), "acme/app").await;
    let catalogue = reqwest::Client::new()
        .get(format!("{host}/v2/_catalog"))
        .bearer_auth(token_for(&server, &bob, "registry:catalog:*").await)
        .send()
        .await
        .unwrap()
        .status();
    eprintln!(
        "step 6: codehub's token {accepted}; the same claims signed by a stranger {stranger}; \
         the catalogue {catalogue}"
    );
    assert_eq!(accepted, StatusCode::OK);
    assert_eq!(stranger, StatusCode::UNAUTHORIZED);
    assert_eq!(catalogue, StatusCode::UNAUTHORIZED);

    // Step 7: carol, who may not push acme/app, is granted no delete. Bob, who may, deletes the
    // image by its digest, and it is gone.
    let scope = "repository:acme/app/web:pull,delete";
    let refused = manifest(
        &token_for(&server, &carol, scope).await,
        Method::DELETE,
        "latest",
    )
    .await;
    let token = token_for(&server, &bob, scope).await;
    let found = manifest(&token, Method::HEAD, "latest").await;
    let digest = found.headers()["docker-content-digest"]
        .to_str()
        .unwrap()
        .to_owned();
    let deleted = manifest(&token, Method::DELETE, &digest).await;
    let gone = manifest(&token, Method::HEAD, "latest").await;
    eprintln!(
        "step 7: carol's delete {}; bob's {}; the tag afterwards {}",
        refused.status(),
        deleted.status(),
        gone.status()
    );
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(deleted.status(), StatusCode::ACCEPTED);
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);

    // Step 8: zot is started again in a new container over the same bucket, and once it is ready
    // the images are there: it keeps nothing of its own.
    let compose = tokio::process::Command::new("docker")
        .args(["compose", "--env-file"])
        .arg(env("CODEHUB_E2E_COMPOSE_ENV"))
        .arg("-f")
        .arg(env("CODEHUB_E2E_COMPOSE"))
        .args(["--profile", "registry", "up", "--detach", "--wait"])
        .args(["--force-recreate", "--no-deps", "registry"])
        .status()
        .await
        .unwrap();
    assert!(compose.success(), "zot was not started again: {compose}");
    until_ready().await;
    let kept = pull(&bob, "acme/pushonly").await;
    eprintln!("step 8: acme/pushonly {:?}", kept.as_ref().map(Vec::len));
    assert_eq!(kept.unwrap(), LAYER);

    // Step 9: bob pushes, as `docker push` does, a Docker schema2 manifest of the image's blobs
    // tagged `docker`, and a schema2 manifest list of it tagged `docker-list`; each is pulled back
    // as it was pushed, in its own media type, and the layer it names with it.
    push(&bob, "acme/app").await.unwrap();
    assert_eq!(pull(&bob, "acme/app").await.unwrap(), LAYER);
    let token = token_for(&server, &bob, "repository:acme/app/web:pull,push").await;
    let tagged = manifest(&token, Method::GET, "latest").await;
    let tagged_digest = tagged.headers()["docker-content-digest"]
        .to_str()
        .unwrap()
        .to_owned();
    let mut untagged: Value = tagged.json().await.unwrap();
    let schema2 = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": DOCKER_MANIFEST,
        "config": {
            "mediaType": "application/vnd.docker.container.image.v1+json",
            "size": untagged["config"]["size"],
            "digest": untagged["config"]["digest"],
        },
        "layers": [{
            "mediaType": "application/vnd.docker.image.rootfs.diff.tar.gzip",
            "size": untagged["layers"][0]["size"],
            "digest": untagged["layers"][0]["digest"],
        }],
    }))
    .unwrap();
    let schema2_digest = digest_of(&schema2);
    let list = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": DOCKER_LIST,
        "manifests": [{
            "mediaType": DOCKER_MANIFEST,
            "size": schema2.len(),
            "digest": schema2_digest,
            "platform": {"architecture": "amd64", "os": "linux"},
        }],
    }))
    .unwrap();
    let list_digest = digest_of(&list);
    let schema2_pushed = manifest_as(
        &token,
        Method::PUT,
        "docker",
        DOCKER_MANIFEST,
        schema2.clone(),
    )
    .await;
    let list_pushed = manifest_as(
        &token,
        Method::PUT,
        "docker-list",
        DOCKER_LIST,
        list.clone(),
    )
    .await;
    eprintln!(
        "step 9: the schema2 manifest pushed {}; the manifest list {}",
        schema2_pushed.status(),
        list_pushed.status()
    );
    assert_eq!(schema2_pushed.status(), StatusCode::CREATED);
    assert_eq!(list_pushed.status(), StatusCode::CREATED);
    for (reference, media_type, body) in [
        ("docker", DOCKER_MANIFEST, &schema2),
        ("docker-list", DOCKER_LIST, &list),
    ] {
        let pulled = manifest_as(&token, Method::GET, reference, media_type, Vec::new()).await;
        assert_eq!(pulled.status(), StatusCode::OK, "{reference}");
        assert_eq!(pulled.headers()["content-type"], media_type, "{reference}");
        assert_eq!(&pulled.bytes().await.unwrap().to_vec(), body, "{reference}");
    }
    let layer = untagged["layers"][0]["digest"].as_str().unwrap().to_owned();
    assert_eq!(blob(&token, &layer).await, LAYER);

    // Step 10: acme/app is deleted holding an image by tag, a manifest stored by digest alone, and
    // the schema2 manifest and manifest list, and its deletion is dated past the retention. Once
    // its name is free, a new repository under it gets none of them, by tag or by digest. The
    // controls: before the purge each is there, and after it the image of acme/pushonly is still
    // pulled.
    untagged["annotations"] = json!({"e2e": "stored by digest alone"});
    let untagged_digest = push_by_digest(&token, serde_json::to_vec(&untagged).unwrap()).await;
    for digest in [&tagged_digest, &untagged_digest] {
        let before = manifest(&token, Method::HEAD, digest).await;
        assert_eq!(before.status(), StatusCode::OK, "{digest} before the purge");
    }
    let docker = [
        (schema2_digest.as_str(), DOCKER_MANIFEST),
        ("docker", DOCKER_MANIFEST),
        (list_digest.as_str(), DOCKER_LIST),
        ("docker-list", DOCKER_LIST),
    ];
    for (reference, media_type) in docker {
        let before = manifest_as(&token, Method::HEAD, reference, media_type, Vec::new()).await;
        assert_eq!(
            before.status(),
            StatusCode::OK,
            "{reference} before the purge"
        );
    }
    claim_the_bucket(&database).await;
    alice.ok(&["repo", "delete", "acme/app"]).await;
    let lowest: i64 = sqlx::query_scalar("select min(id) from repositories")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(lowest, first);
    sqlx::query("update repositories set deleted_at = 0 where deleted_at is not null")
        .execute(&mut connection)
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while alice.ch(&["repo", "create", "acme/app"]).await.code != Some(0) {
        assert!(Instant::now() < deadline, "acme/app was not purged");
        // The second look is due at once, as the deletion is past its retention.
        sqlx::query("update repositories set purge_looked_at = 0 where purge_looked_at > 0")
            .execute(&mut connection)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    grant("acme/app", &bob, &["--image-pull", "--image-push"]).await;
    let found = pull(&bob, "acme/app").await;
    let token = token_for(&server, &bob, "repository:acme/app/web:pull").await;
    let by_tagged_digest = manifest(&token, Method::GET, &tagged_digest).await.status();
    let by_untagged_digest = manifest(&token, Method::GET, &untagged_digest)
        .await
        .status();
    let mut by_docker = Vec::new();
    for (reference, media_type) in docker {
        let after = manifest_as(&token, Method::GET, reference, media_type, Vec::new()).await;
        by_docker.push((reference, after.status()));
    }
    eprintln!(
        "step 10: the purged image {:?}; by its digest {by_tagged_digest}; the manifest stored by \
         digest alone {by_untagged_digest}; the schema2 manifest and list {by_docker:?}",
        found.as_ref().map(Vec::len)
    );
    assert!(found.is_err() && !is_denied(&found));
    assert_eq!(by_tagged_digest, StatusCode::NOT_FOUND);
    assert_eq!(by_untagged_digest, StatusCode::NOT_FOUND);
    for (reference, status) in by_docker {
        assert_eq!(status, StatusCode::NOT_FOUND, "{reference} after the purge");
    }
    assert_eq!(pull(&bob, "acme/pushonly").await.unwrap(), LAYER);

    // Step 11: requests that a proxy forwarded, answered 200, 401 and 404, leave the address they
    // were forwarded for out of zot's log, which starts at `warn` (issue #608).
    let forwarded = "203.0.113.77";
    let token = token_for(&server, &bob, "repository:acme/pushonly/web:pull").await;
    let answered = |token: Option<String>, path: &'static str| {
        let request = reqwest::Client::new()
            .get(format!("{host}{path}"))
            .header("X-Forwarded-For", forwarded);
        let request = match token {
            Some(token) => request.bearer_auth(token),
            None => request,
        };
        async move { request.send().await.unwrap().status() }
    };
    let statuses = [
        answered(Some(token.clone()), "/v2/acme/pushonly/web/tags/list").await,
        answered(None, "/v2/acme/pushonly/web/tags/list").await,
        answered(Some(token), "/v2/acme/pushonly/web/manifests/absent").await,
    ];
    let logs = tokio::process::Command::new("docker")
        .args(["compose", "--env-file"])
        .arg(env("CODEHUB_E2E_COMPOSE_ENV"))
        .arg("-f")
        .arg(env("CODEHUB_E2E_COMPOSE"))
        .args(["--profile", "registry", "logs", "--no-color", "registry"])
        .output()
        .await
        .unwrap();
    let logged = format!(
        "{}{}",
        String::from_utf8_lossy(&logs.stdout),
        String::from_utf8_lossy(&logs.stderr)
    );
    eprintln!(
        "step 11: answered {statuses:?}; zot logged {} bytes",
        logged.len()
    );
    assert_eq!(
        statuses,
        [
            StatusCode::OK,
            StatusCode::UNAUTHORIZED,
            StatusCode::NOT_FOUND
        ]
    );
    assert!(logs.status.success(), "zot's log was not read: {logged}");
    assert!(!logged.contains(forwarded), "{logged}");
}
