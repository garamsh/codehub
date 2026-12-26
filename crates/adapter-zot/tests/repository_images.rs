//! The purge of a repository's images: the layouts written to the RustFS the checks run
//! (`dev/test.env`) where zot keeps them, under an organisation no other test uses, and zot's API
//! answered in process as zot answers it: its catalogue paged and asked for a repository scope with
//! no name, a deletion taking only a token for its own name, and a manifest refused deletion while
//! an index lists it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use adapter_zot::{Settings, Store, ZotImages};
use app::port::driven::registry::registry_token_issuance::{
    GrantedEntry, IssuedToken, RegistryTokenIssuance, TokenIssuanceError,
};
use app::port::driven::registry::repository_images::{
    Holding, RepositoryImages, RepositoryImagesError,
};
use axum::Router;
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use reqwest::{Method, StatusCode};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};

const IMAGE: &str = "application/vnd.oci.image.manifest.v1+json";
const INDEX: &str = "application/vnd.oci.image.index.v1+json";

#[cfg(test)]
/// A hold that never runs short.
fn held_long<'a>() -> Holding<'a> {
    Box::pin(async { Duration::MAX })
}

#[cfg(test)]
fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set; run through `make test`"))
}

/// A token that is the grant it carries, readable by the registry of these tests.
struct Plain;

#[async_trait::async_trait]
impl RegistryTokenIssuance for Plain {
    async fn issue(
        &self,
        _: &str,
        service: &str,
        entries: &[GrantedEntry],
        _: i64,
        _: i64,
    ) -> Result<IssuedToken, TokenIssuanceError> {
        let entries: Vec<String> = entries
            .iter()
            .map(|entry| {
                let actions: Vec<_> = entry.actions.iter().map(|a| a.as_str()).collect();
                format!("{}:{}:{}", entry.kind, entry.name, actions.join(","))
            })
            .collect();
        Ok(IssuedToken {
            token: format!("{service}/{}", entries.join(" ")),
            expires_in: 300,
        })
    }
}

/// The registry: the manifests each name holds, the manifests each index lists, every deletion it
/// took in order, and whether it fails deletions.
#[derive(Default)]
struct Registry {
    names: Mutex<BTreeMap<String, BTreeSet<String>>>,
    lists: Mutex<BTreeMap<String, Vec<String>>>,
    deleted: Mutex<Vec<String>>,
    broken: Mutex<bool>,
}

/// One name of `held` after `last`, with the link to the next page where there is one.
#[cfg(test)]
fn page(held: &[String], last: Option<&str>) -> Response {
    let mut rest = held.iter().filter(|name| Some(name.as_str()) > last);
    let shown: Vec<_> = rest.next().into_iter().collect();
    let body = format!("{{\"repositories\":{shown:?}}}");
    match (shown.first(), rest.next()) {
        (Some(shown), Some(_)) => {
            let link = format!("</v2/_catalog?n=1&last={shown}>; rel=\"next\"");
            ([("link", link)], body).into_response()
        }
        _ => body.into_response(),
    }
}

#[cfg(test)]
async fn answer(State(registry): State<Arc<Registry>>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    let token = request.headers()["authorization"].to_str().unwrap();
    if path == "/v2/_catalog" {
        if token != "Bearer registry/repository::pull" {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let query = request.uri().query().unwrap_or_default();
        let last = query.split('&').find_map(|pair| pair.strip_prefix("last="));
        let held: Vec<_> = registry.names.lock().unwrap().keys().cloned().collect();
        return page(&held, last);
    }
    let (name, digest) = path
        .strip_prefix("/v2/")
        .and_then(|path| path.split_once("/manifests/"))
        .unwrap();
    if request.method() != Method::DELETE
        || token != format!("Bearer registry/repository:{name}:delete")
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if *registry.broken.lock().unwrap() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let mut names = registry.names.lock().unwrap();
    let mut lists = registry.lists.lock().unwrap();
    let held = names.entry(name.to_owned()).or_default();
    if lists
        .values()
        .any(|listed| listed.iter().any(|d| d == digest))
    {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if !held.remove(digest) {
        return StatusCode::NOT_FOUND.into_response();
    }
    lists.remove(digest);
    registry
        .deleted
        .lock()
        .unwrap()
        .push(format!("{name}@{digest}"));
    StatusCode::ACCEPTED.into_response()
}

/// An organisation no other test or run uses.
#[cfg(test)]
fn fresh_organisation() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let clock = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!(
        "zot-{clock}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

#[cfg(test)]
fn bucket() -> (Bucket, Credentials) {
    let bucket = Bucket::new(
        env("CODEHUB_TEST_S3_ENDPOINT").parse().unwrap(),
        UrlStyle::Path,
        env("CODEHUB_TEST_S3_BUCKET"),
        env("CODEHUB_TEST_S3_REGION"),
    )
    .unwrap();
    let credentials = Credentials::new(
        env("CODEHUB_TEST_S3_ACCESS_KEY"),
        env("CODEHUB_TEST_S3_SECRET_KEY"),
    );
    (bucket, credentials)
}

/// Sends `method` on `key` of the bucket with `body`, and answers the status.
#[cfg(test)]
async fn raw(method: Method, key: &str, body: Vec<u8>) -> StatusCode {
    let (bucket, credentials) = bucket();
    let expiry = Duration::from_secs(60);
    let url = match method.as_str() {
        "PUT" => bucket.put_object(Some(&credentials), key).sign(expiry),
        "DELETE" => bucket.delete_object(Some(&credentials), key).sign(expiry),
        _ => bucket.head_object(Some(&credentials), key).sign(expiry),
    };
    let answer = reqwest::Client::new()
        .request(method, url)
        .body(body)
        .send()
        .await;
    answer.unwrap().status()
}

/// The layout of each image name, under `oci/oci/` where zot keeps it: the manifests its
/// `index.json` lists, as digest and media type, and a blob beside it.
#[cfg(test)]
struct Layouts {
    keys: Vec<String>,
}

#[cfg(test)]
impl Layouts {
    async fn write(images: &[(&str, &[(&str, &str)])]) -> Self {
        let mut keys = Vec::new();
        for (name, manifests) in images {
            let listed: Vec<String> = manifests
                .iter()
                .map(|(digest, media_type)| {
                    format!(r#"{{"mediaType":"{media_type}","digest":"{digest}","size":2}}"#)
                })
                .collect();
            let index = format!(
                r#"{{"schemaVersion":2,"manifests":[{}]}}"#,
                listed.join(",")
            );
            for (key, body) in [
                (format!("oci/oci/{name}/index.json"), index.into_bytes()),
                (format!("oci/oci/{name}/blobs/sha256/00"), b"{}".to_vec()),
            ] {
                assert_eq!(raw(Method::PUT, &key, body).await, StatusCode::OK);
                keys.push(key);
            }
        }
        Self { keys }
    }

    async fn remove(self) {
        for key in self.keys {
            raw(Method::DELETE, &key, Vec::new()).await;
        }
    }
}

/// A registry holding `images`, as name and digests, whose indexes list `lists`, and the adapter
/// over it and the layouts.
#[cfg(test)]
async fn registry(
    images: &[(&str, &[&str])],
    lists: &[(&str, &[&str])],
) -> (Arc<Registry>, ZotImages) {
    let registry = Arc::new(Registry::default());
    for (name, digests) in images {
        let mut names = registry.names.lock().unwrap();
        let held = names.entry((*name).to_owned()).or_default();
        held.extend(digests.iter().map(|digest| (*digest).to_owned()));
    }
    for (index, listed) in lists {
        let listed = listed.iter().map(|digest| (*digest).to_owned()).collect();
        registry
            .lists
            .lock()
            .unwrap()
            .insert((*index).to_owned(), listed);
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let router = Router::new().fallback(answer).with_state(registry.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let (endpoint, region, bucket, access_key, secret_key) = (
        env("CODEHUB_TEST_S3_ENDPOINT"),
        env("CODEHUB_TEST_S3_REGION"),
        env("CODEHUB_TEST_S3_BUCKET"),
        env("CODEHUB_TEST_S3_ACCESS_KEY"),
        env("CODEHUB_TEST_S3_SECRET_KEY"),
    );
    let images = ZotImages::new(Settings {
        url: &url,
        service: "registry".to_owned(),
        issuance: Arc::new(Plain),
        store: Store {
            endpoint: &endpoint,
            region: &region,
            bucket: &bucket,
            access_key: &access_key,
            secret_key: &secret_key,
        },
        connect: Duration::from_secs(5),
        read: Duration::from_secs(5),
        tls: None,
    })
    .unwrap();
    (registry, images)
}

/// Every manifest left, as `name@digest`.
#[cfg(test)]
fn left(registry: &Registry) -> Vec<String> {
    let names = registry.names.lock().unwrap();
    names
        .iter()
        .flat_map(|(name, digests)| digests.iter().map(move |digest| format!("{name}@{digest}")))
        .collect()
}

#[tokio::test]
async fn removes_every_manifest_of_the_repository_tagged_or_not_and_no_other_and_repeats_safely() {
    let org = fresh_organisation();
    let (api, nested) = (format!("{org}/app/api"), format!("{org}/app/web/nested"));
    let (other_repo, longer) = (format!("{org}/app2/api"), format!("{org}/application/api"));
    // api holds a tagged manifest and one pushed by digest alone, nested an index listing two
    // platforms; the layout lists every one of them, the index after what it lists.
    let layouts = Layouts::write(&[
        (
            api.as_str(),
            &[("sha256:a", IMAGE), ("sha256:b", IMAGE)][..],
        ),
        (
            &nested,
            &[
                ("sha256:c", IMAGE),
                ("sha256:d", IMAGE),
                ("sha256:i", INDEX),
            ],
        ),
        (other_repo.as_str(), &[("sha256:e", IMAGE)][..]),
        (longer.as_str(), &[("sha256:f", IMAGE)][..]),
    ])
    .await;
    let (registry, images) = registry(
        &[
            (api.as_str(), &["sha256:a", "sha256:b"][..]),
            (nested.as_str(), &["sha256:c", "sha256:d", "sha256:i"][..]),
            (other_repo.as_str(), &["sha256:e"][..]),
            (longer.as_str(), &["sha256:f"][..]),
        ],
        &[("sha256:i", &["sha256:c", "sha256:d"][..])],
    )
    .await;
    let (organisation, name) = (org.parse().unwrap(), "app".parse().unwrap());

    let first = images
        .purge_repository(&organisation, &name, &held_long)
        .await;
    let after_one = left(&registry);
    let second = images
        .purge_repository(&organisation, &name, &held_long)
        .await;
    let deleted = registry.deleted.lock().unwrap().clone();
    layouts.remove().await;

    first.unwrap();
    second.unwrap();
    let kept = vec![
        format!("{other_repo}@sha256:e"),
        format!("{longer}@sha256:f"),
    ];
    assert_eq!(after_one, kept);
    assert_eq!(left(&registry), kept);
    assert_eq!(
        deleted,
        [
            format!("{api}@sha256:a"),
            format!("{api}@sha256:b"),
            format!("{nested}@sha256:i"),
            format!("{nested}@sha256:c"),
            format!("{nested}@sha256:d"),
        ]
    );
}

#[tokio::test]
async fn deletes_again_what_was_refused_while_an_index_listed_it() {
    let org = fresh_organisation();
    let web = format!("{org}/app/web");
    // Two indexes, the outer listing the inner, which lists the image: only the outer is free to
    // go first, and each pass frees the next.
    let layouts = Layouts::write(&[(
        &web,
        &[
            ("sha256:image", IMAGE),
            ("sha256:inner", INDEX),
            ("sha256:outer", INDEX),
        ],
    )])
    .await;
    let (registry, images) = registry(
        &[(
            web.as_str(),
            &["sha256:image", "sha256:inner", "sha256:outer"][..],
        )],
        &[
            ("sha256:inner", &["sha256:image"][..]),
            ("sha256:outer", &["sha256:inner"][..]),
        ],
    )
    .await;
    let (organisation, name) = (org.parse().unwrap(), "app".parse().unwrap());

    let purged = images
        .purge_repository(&organisation, &name, &held_long)
        .await;
    layouts.remove().await;

    purged.unwrap();
    assert_eq!(left(&registry), Vec::<String>::new());
    assert_eq!(
        registry.deleted.lock().unwrap().clone(),
        [
            format!("{web}@sha256:outer"),
            format!("{web}@sha256:inner"),
            format!("{web}@sha256:image"),
        ]
    );
}

#[tokio::test]
async fn fails_where_an_index_outside_the_repository_keeps_listing_a_manifest() {
    let org = fresh_organisation();
    let web = format!("{org}/app/web");
    let layouts = Layouts::write(&[(web.as_str(), &[("sha256:image", IMAGE)][..])]).await;
    let (registry, images) = registry(
        &[(web.as_str(), &["sha256:image"][..])],
        &[("sha256:elsewhere", &["sha256:image"][..])],
    )
    .await;
    let (organisation, name) = (org.parse().unwrap(), "app".parse().unwrap());

    let purged = images
        .purge_repository(&organisation, &name, &held_long)
        .await;
    layouts.remove().await;

    assert!(matches!(purged, Err(RepositoryImagesError::Backend(_))));
    assert_eq!(left(&registry), [format!("{web}@sha256:image")]);
}

#[tokio::test]
async fn a_deletion_the_registry_refuses_fails_the_purge_and_the_next_one_finishes_it() {
    let org = fresh_organisation();
    let api = format!("{org}/app/api");
    let layouts = Layouts::write(&[(api.as_str(), &[("sha256:a", IMAGE)][..])]).await;
    let (registry, images) = registry(&[(api.as_str(), &["sha256:a"][..])], &[]).await;
    let (organisation, name) = (org.parse().unwrap(), "app".parse().unwrap());
    *registry.broken.lock().unwrap() = true;

    let refused = images
        .purge_repository(&organisation, &name, &held_long)
        .await;
    let after_refusal = left(&registry);
    *registry.broken.lock().unwrap() = false;
    let finished = images
        .purge_repository(&organisation, &name, &held_long)
        .await;
    layouts.remove().await;

    assert!(refused.is_err());
    assert_eq!(after_refusal.len(), 1);
    finished.unwrap();
    assert_eq!(left(&registry), Vec::<String>::new());
}

#[tokio::test]
async fn sends_no_deletion_that_could_outlast_the_hold_on_the_name() {
    let org = fresh_organisation();
    let api = format!("{org}/app/api");
    let layouts = Layouts::write(&[(
        api.as_str(),
        &[("sha256:a", IMAGE), ("sha256:b", IMAGE)][..],
    )])
    .await;
    let (registry, images) = registry(&[(api.as_str(), &["sha256:a", "sha256:b"][..])], &[]).await;
    let (organisation, name) = (org.parse().unwrap(), "app".parse().unwrap());
    // Asked before each deletion, which may take a minute: long enough the first time only.
    let asked = AtomicU64::new(0);
    let held = || -> Holding<'_> {
        let left = Duration::from_secs(61 - asked.fetch_add(1, Ordering::Relaxed));
        Box::pin(async move { left })
    };

    let purged = images.purge_repository(&organisation, &name, &held).await;
    layouts.remove().await;

    assert_eq!(purged, Err(RepositoryImagesError::NotHeld));
    assert_eq!(left(&registry), [format!("{api}@sha256:b")]);
}

#[tokio::test]
async fn purges_nothing_where_the_repository_holds_no_layout() {
    let org = fresh_organisation();
    let (registry, images) = registry(&[], &[]).await;
    let (organisation, name) = (org.parse().unwrap(), "app".parse().unwrap());

    images
        .purge_repository(&organisation, &name, &held_long)
        .await
        .unwrap();

    assert_eq!(
        registry.deleted.lock().unwrap().clone(),
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn fails_where_the_catalogue_lists_a_name_whose_layout_is_not_where_zot_keeps_it() {
    let org = fresh_organisation();
    let web = format!("{org}/app/web");
    // The layout where it would be without zot's storage root: under `oci/` once.
    let elsewhere = format!("oci/{web}/index.json");
    let index = r#"{"schemaVersion":2,"manifests":[]}"#.as_bytes().to_vec();
    assert_eq!(raw(Method::PUT, &elsewhere, index).await, StatusCode::OK);
    let (registry, images) = registry(&[(web.as_str(), &["sha256:a"][..])], &[]).await;
    let (organisation, name) = (org.parse().unwrap(), "app".parse().unwrap());

    let purged = images
        .purge_repository(&organisation, &name, &held_long)
        .await;
    raw(Method::DELETE, &elsewhere, Vec::new()).await;

    assert!(matches!(purged, Err(RepositoryImagesError::Backend(_))));
    assert_eq!(left(&registry), [format!("{web}@sha256:a")]);
}
