//! A repository's images in a CNCF Distribution registry (ADR 0073): its manifests through the
//! registry's HTTP API, and what it stores for their names in the bucket of its S3 driver.

use std::fmt;
use std::time::Duration;

use app::domain::name::{OrganisationName, RepositoryName};
use app::port::driven::repository_images::{RepositoryImages, RepositoryImagesError};
use reqwest::header::{ACCEPT, LINK};
use reqwest::{Client, Method, Response, StatusCode};
use rusty_s3::{Bucket, Credentials, UrlStyle};
use serde::Deserialize;

/// Where the registry's S3 driver keeps a name's links, with no `rootdirectory` set.
const REPOSITORIES: &str = "docker/registry/v2/repositories/";
/// How long a request to the registry's store stays valid.
const EXPIRY: Duration = Duration::from_secs(60);
/// The manifest types a tag may point at; without them the registry answers with a conversion,
/// whose digest is not the stored one.
const MANIFEST_TYPES: &str = "application/vnd.oci.image.manifest.v1+json, \
     application/vnd.oci.image.index.v1+json, \
     application/vnd.docker.distribution.manifest.v2+json, \
     application/vnd.docker.distribution.manifest.list.v2+json";

/// Where the registry and its storage are.
pub struct Settings<'a> {
    /// The URL of the registry's HTTP API.
    pub registry_url: &'a str,
    /// The URL of the S3-compatible store the registry keeps its data in, addressed by path.
    pub endpoint: &'a str,
    /// The store's region.
    pub region: &'a str,
    /// The registry's bucket.
    pub bucket: &'a str,
    /// The access key of the store.
    pub access_key: &'a str,
    /// The secret key of the store.
    pub secret_key: &'a str,
    /// The most time to establish a connection.
    pub connect: Duration,
    /// The most time to wait for a response and for each next byte of it.
    pub read: Duration,
}

/// Why the adapter could not be built; carries a description.
#[derive(Debug)]
pub struct InvalidSettings(String);

impl fmt::Display for InvalidSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidSettings {}

/// The images of a Distribution registry.
pub struct DistributionImages {
    registry: String,
    client: Client,
    bucket: Bucket,
    credentials: Credentials,
}

#[derive(Deserialize)]
struct Catalogue {
    repositories: Vec<String>,
}

#[derive(Deserialize)]
struct Tags {
    /// `null` once a name has no tag left.
    tags: Option<Vec<String>>,
}

fn backend(failure: impl fmt::Display) -> RepositoryImagesError {
    RepositoryImagesError::Backend(failure.to_string())
}

fn transport(failure: reqwest::Error) -> RepositoryImagesError {
    backend(failure.without_url())
}

fn status(response: &Response) -> RepositoryImagesError {
    backend(format!("the registry answered {}", response.status()))
}

/// The `last` of the next page a `Link` header names, `<url?last=…&n=…>; rel="next"`.
fn next(response: &Response) -> Option<String> {
    last(response.headers().get(LINK)?.to_str().ok()?)
}

fn last(link: &str) -> Option<String> {
    let (_, query) = link.split_once('<')?.1.split_once('>')?.0.split_once('?')?;
    let value = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("last="))?;
    // A name holds `/`, which the header percent-encodes; a name holds no other encoded byte.
    Some(value.replace("%2F", "/").replace("%2f", "/"))
}

impl DistributionImages {
    /// The images of the registry `settings` names.
    ///
    /// # Errors
    ///
    /// [`InvalidSettings`] where the store's URL or the HTTP client cannot be used.
    pub fn new(settings: &Settings<'_>) -> Result<Self, InvalidSettings> {
        let invalid = |failure: String| InvalidSettings(failure);
        let endpoint = settings
            .endpoint
            .parse()
            .map_err(|error| invalid(format!("the registry's store URL: {error}")))?;
        let bucket = Bucket::new(
            endpoint,
            UrlStyle::Path,
            settings.bucket.to_owned(),
            settings.region.to_owned(),
        )
        .map_err(|error| invalid(format!("the registry's bucket: {error}")))?;
        let client = Client::builder()
            .connect_timeout(settings.connect)
            .read_timeout(settings.read)
            .build()
            .map_err(|error| invalid(error.to_string()))?;
        Ok(Self {
            registry: settings.registry_url.trim_end_matches('/').to_owned(),
            client,
            bucket,
            credentials: Credentials::new(settings.access_key, settings.secret_key),
        })
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        token: &str,
    ) -> Result<Response, RepositoryImagesError> {
        self.client
            .request(method, format!("{}{path}", self.registry))
            .bearer_auth(token)
            .header(ACCEPT, MANIFEST_TYPES)
            .send()
            .await
            .map_err(transport)
    }

    /// Every tag of `name`; none where the registry does not know it.
    async fn tags(&self, token: &str, name: &str) -> Result<Vec<String>, RepositoryImagesError> {
        let mut tags = Vec::new();
        let mut path = format!("/v2/{name}/tags/list?n=100");
        loop {
            let response = self.request(Method::GET, &path, token).await?;
            if response.status() == StatusCode::NOT_FOUND {
                return Ok(tags);
            }
            if !response.status().is_success() {
                return Err(status(&response));
            }
            let following = next(&response);
            let body = response.bytes().await.map_err(transport)?;
            let page: Tags = serde_json::from_slice(&body).map_err(backend)?;
            tags.extend(page.tags.unwrap_or_default());
            let Some(after) = following else {
                return Ok(tags);
            };
            path = format!("/v2/{name}/tags/list?n=100&last={after}");
        }
    }
}

#[async_trait::async_trait]
impl RepositoryImages for DistributionImages {
    async fn names(
        &self,
        token: &str,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<Vec<String>, RepositoryImagesError> {
        let prefix = format!("{organisation}/{repository}/");
        let mut names = Vec::new();
        let mut path = "/v2/_catalog?n=1000".to_owned();
        loop {
            let response = self.request(Method::GET, &path, token).await?;
            if !response.status().is_success() {
                return Err(status(&response));
            }
            let following = next(&response);
            let body = response.bytes().await.map_err(transport)?;
            let page: Catalogue = serde_json::from_slice(&body).map_err(backend)?;
            names.extend(
                page.repositories
                    .into_iter()
                    .filter(|name| name.starts_with(&prefix)),
            );
            let Some(after) = following else {
                return Ok(names);
            };
            path = format!("/v2/_catalog?n=1000&last={after}");
        }
    }

    /// A manifest no tag points at is not listed by the API; [`Self::remove_stored`] removes its
    /// link, after which the registry's garbage collection removes it.
    async fn delete_manifests(&self, token: &str, name: &str) -> Result<(), RepositoryImagesError> {
        for tag in self.tags(token, name).await? {
            let path = format!("/v2/{name}/manifests/{tag}");
            let found = self.request(Method::HEAD, &path, token).await?;
            // Two tags of one manifest: deleting through the first removed both.
            if found.status() == StatusCode::NOT_FOUND {
                continue;
            }
            if !found.status().is_success() {
                return Err(status(&found));
            }
            let digest = found
                .headers()
                .get("docker-content-digest")
                .and_then(|digest| digest.to_str().ok())
                .ok_or_else(|| backend("the registry named no digest for a manifest"))?;
            let path = format!("/v2/{name}/manifests/{digest}");
            let deleted = self.request(Method::DELETE, &path, token).await?;
            if !deleted.status().is_success() && deleted.status() != StatusCode::NOT_FOUND {
                return Err(status(&deleted));
            }
        }
        Ok(())
    }

    async fn remove_stored(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<u64, RepositoryImagesError> {
        s3_prefix::remove_batch(
            &self.client,
            &self.bucket,
            &self.credentials,
            &format!("{REPOSITORIES}{organisation}/{repository}/"),
            EXPIRY,
        )
        .await
        .map_err(backend)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_page_a_link_header_names() {
        let link = "</v2/_catalog?last=acme%2Fwidget%2Fapp&n=1000>; rel=\"next\"";
        assert_eq!(last(link).as_deref(), Some("acme/widget/app"));
        assert_eq!(last("</v2/_catalog?n=1000>; rel=\"next\""), None);
    }
}
