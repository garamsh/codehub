//! The purge of a repository's images against a registry in process: one that answers the
//! Distribution API as CNCF Distribution does, paged, and takes only a token for the request's own
//! scope.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adapter_distribution::{DistributionImages, Settings};
use app::port::driven::registry::registry_token_issuance::{
    GrantedEntry, IssuedToken, RegistryTokenIssuance, TokenIssuanceError,
};
use app::port::driven::registry::repository_images::{RepositoryImages, RepositoryImagesError};
use axum::Router;
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use reqwest::{Method, StatusCode};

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

/// The registry: the digest each tag of each name points at, and whether it refuses deletions.
#[derive(Default)]
struct Registry {
    names: Mutex<BTreeMap<String, BTreeMap<String, String>>>,
    broken: Mutex<bool>,
}

/// One entry of `held` after `last`, with the link to the next page where there is one.
#[cfg(test)]
fn page(path: &str, field: &str, held: &[String], last: Option<&str>) -> Response {
    let mut rest = held.iter().filter(|name| Some(name.as_str()) > last);
    let shown: Vec<_> = rest.next().into_iter().collect();
    let body = format!("{{\"{field}\":{shown:?}}}");
    match (shown.first(), rest.next()) {
        (Some(shown), Some(_)) => {
            let after = shown.replace('/', "%2F");
            let link = format!("<{path}?last={after}&n=1>; rel=\"next\"");
            ([("link", link)], body).into_response()
        }
        _ => body.into_response(),
    }
}

#[cfg(test)]
async fn answer(State(registry): State<Arc<Registry>>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    let query = request.uri().query().unwrap_or_default().to_owned();
    let last = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("last="))
        .map(|last| last.replace("%2F", "/"));
    let token = request.headers()["authorization"].to_str().unwrap();
    let allowed = |scope: String| token == format!("Bearer registry/{scope}");
    let mut names = registry.names.lock().unwrap();
    if path == "/v2/_catalog" {
        if !allowed("registry:catalog:*".to_owned()) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let held: Vec<_> = names.keys().cloned().collect();
        return page(&path, "repositories", &held, last.as_deref());
    }
    let (name, rest) = path
        .strip_prefix("/v2/")
        .and_then(|path| {
            path.split_once("/tags/")
                .or_else(|| path.split_once("/manifests/"))
        })
        .unwrap();
    if !allowed(format!("repository:{name}:pull,delete")) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let tags = names.get_mut(name).unwrap();
    if path.ends_with("/tags/list") {
        let held: Vec<_> = tags.keys().cloned().collect();
        return page(&path, "tags", &held, last.as_deref());
    }
    if request.method() == Method::DELETE {
        if *registry.broken.lock().unwrap() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        let held = tags.len();
        tags.retain(|_, digest| digest != rest);
        return if tags.len() < held {
            StatusCode::ACCEPTED.into_response()
        } else {
            StatusCode::NOT_FOUND.into_response()
        };
    }
    match tags.get(rest) {
        Some(digest) => [("docker-content-digest", digest.clone())].into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A registry holding `images`, as name, tag and digest, and the adapter over it.
#[cfg(test)]
async fn registry(images: &[(&str, &str, &str)]) -> (Arc<Registry>, DistributionImages) {
    let registry = Arc::new(Registry::default());
    for (name, tag, digest) in images {
        let mut names = registry.names.lock().unwrap();
        let tags = names.entry((*name).to_owned()).or_default();
        tags.insert((*tag).to_owned(), (*digest).to_owned());
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let router = Router::new().fallback(answer).with_state(registry.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let images = DistributionImages::new(Settings {
        url: &url,
        service: "registry".to_owned(),
        issuance: Arc::new(Plain),
        connect: Duration::from_secs(5),
        read: Duration::from_secs(5),
    })
    .unwrap();
    (registry, images)
}

/// The name and tag of every image left.
#[cfg(test)]
fn left(registry: &Registry) -> Vec<(String, String)> {
    let names = registry.names.lock().unwrap();
    names
        .iter()
        .flat_map(|(name, tags)| tags.keys().map(|tag| (name.clone(), tag.clone())))
        .collect()
}

#[tokio::test]
async fn removes_every_tagged_image_of_the_repository_and_no_other_and_repeats_safely() {
    let (registry, images) = registry(&[
        ("acme/app/api", "1", "sha256:a"),
        ("acme/app/api", "latest", "sha256:a"),
        ("acme/app/api", "2", "sha256:b"),
        ("acme/app/web/nested", "1", "sha256:c"),
        ("acme/app2/api", "1", "sha256:a"),
        ("acme/application", "1", "sha256:a"),
        ("other/app/api", "1", "sha256:a"),
        ("xacme/app/api", "1", "sha256:a"),
    ])
    .await;
    let (organisation, name) = ("acme".parse().unwrap(), "app".parse().unwrap());

    images
        .purge_repository(&organisation, &name, &|| Duration::MAX)
        .await
        .unwrap();
    let after_one = left(&registry);
    images
        .purge_repository(&organisation, &name, &|| Duration::MAX)
        .await
        .unwrap();

    let kept = [
        "acme/app2/api",
        "acme/application",
        "other/app/api",
        "xacme/app/api",
    ]
    .map(|name| (name.to_owned(), "1".to_owned()));
    assert_eq!(after_one, kept);
    assert_eq!(left(&registry), kept);
}

#[tokio::test]
async fn a_deletion_the_registry_refuses_fails_the_purge_and_the_next_one_finishes_it() {
    let (registry, images) = registry(&[("acme/app/api", "1", "sha256:a")]).await;
    let (organisation, name) = ("acme".parse().unwrap(), "app".parse().unwrap());
    *registry.broken.lock().unwrap() = true;

    assert!(
        images
            .purge_repository(&organisation, &name, &|| Duration::MAX)
            .await
            .is_err()
    );
    assert_eq!(left(&registry).len(), 1);
    *registry.broken.lock().unwrap() = false;
    images
        .purge_repository(&organisation, &name, &|| Duration::MAX)
        .await
        .unwrap();

    assert_eq!(left(&registry), []);
}

#[tokio::test]
async fn sends_no_deletion_that_could_outlast_the_hold_on_the_name() {
    let (registry, images) = registry(&[
        ("acme/app/api", "1", "sha256:a"),
        ("acme/app/api", "2", "sha256:b"),
    ])
    .await;
    let (organisation, name) = ("acme".parse().unwrap(), "app".parse().unwrap());
    // Asked before each deletion, which may take a minute: long enough the first time only.
    let asked = AtomicU64::new(0);
    let held = || Duration::from_secs(61 - asked.fetch_add(1, Ordering::Relaxed));

    let purged = images.purge_repository(&organisation, &name, &held).await;

    assert_eq!(purged, Err(RepositoryImagesError::NotHeld));
    assert_eq!(
        left(&registry),
        [("acme/app/api".to_owned(), "2".to_owned())]
    );
}
