//! Removal of a repository's images from a CNCF Distribution registry through the OCI
//! Distribution API: every manifest a tag points at, by digest (ADR 0073).
//!
//! It serves the registry that runs until zot replaces it (ADR 0097), and goes with it.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use app::domain::registry::image::ImageAction;
use app::domain::tenancy::name::{OrganisationName, RepositoryName};
use app::port::driven::registry::registry_token_issuance::{GrantedEntry, RegistryTokenIssuance};
use app::port::driven::registry::repository_images::{
    NameHeld, RepositoryImages, RepositoryImagesError,
};
use reqwest::header::{ACCEPT, LINK};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode};
use serde::Deserialize;

/// Whom the tokens name.
const SUBJECT: &str = "codehub-purge";
/// The longest a deletion may take, from its connection to the end of its answer.
const DELETION_LIMIT: Duration = Duration::from_secs(60);
/// How long a token lasts, in seconds. Each request carries one of its own.
const TOKEN_LIFETIME: i64 = 300;
/// The manifest types a tag may point at; without them the registry answers with a conversion,
/// whose digest is not the stored one.
const MANIFEST_TYPES: &str = "application/vnd.oci.image.manifest.v1+json, \
     application/vnd.oci.image.index.v1+json, \
     application/vnd.docker.distribution.manifest.v2+json, \
     application/vnd.docker.distribution.manifest.list.v2+json";

/// Where the registry is and what it accepts.
pub struct Settings<'a> {
    /// The URL of the registry's HTTP API.
    pub url: &'a str,
    /// The registry's service name, the `aud` of its tokens.
    pub service: String,
    /// Signs the tokens, which are handed to the registry alone.
    pub issuance: Arc<dyn RegistryTokenIssuance>,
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
    url: String,
    service: String,
    issuance: Arc<dyn RegistryTokenIssuance>,
    client: Client,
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

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// What reading the catalogue takes.
fn catalogue() -> GrantedEntry {
    GrantedEntry {
        kind: "registry".to_owned(),
        name: "catalog".to_owned(),
        actions: vec![ImageAction::Every],
    }
}

/// What reading and deleting the images of `name` takes.
fn removal(name: &str) -> GrantedEntry {
    GrantedEntry {
        kind: "repository".to_owned(),
        name: name.to_owned(),
        actions: vec![ImageAction::Pull, ImageAction::Delete],
    }
}

impl DistributionImages {
    /// The images of the registry `settings` names.
    ///
    /// # Errors
    ///
    /// [`InvalidSettings`] where the registry's URL is not an `http` or `https` one or the HTTP
    /// client cannot be built.
    pub fn new(settings: Settings<'_>) -> Result<Self, InvalidSettings> {
        let url = reqwest::Url::parse(settings.url)
            .map_err(|error| InvalidSettings(format!("the registry's URL: {error}")))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(InvalidSettings(
                "the registry's URL is not an http or https one".to_owned(),
            ));
        }
        let client = Client::builder()
            .connect_timeout(settings.connect)
            .read_timeout(settings.read)
            .build()
            .map_err(|error| InvalidSettings(error.to_string()))?;
        Ok(Self {
            url: settings.url.trim_end_matches('/').to_owned(),
            service: settings.service,
            issuance: settings.issuance,
            client,
        })
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        granted: &GrantedEntry,
    ) -> Result<Response, RepositoryImagesError> {
        let request = self.authorised(method, path, granted).await?;
        request.send().await.map_err(transport)
    }

    /// A request carrying a token for `granted`, not sent yet.
    async fn authorised(
        &self,
        method: Method,
        path: &str,
        granted: &GrantedEntry,
    ) -> Result<RequestBuilder, RepositoryImagesError> {
        let issued_at = now();
        let issued = self
            .issuance
            .issue(
                SUBJECT,
                &self.service,
                std::slice::from_ref(granted),
                issued_at,
                issued_at.saturating_add(TOKEN_LIFETIME),
            )
            .await
            .map_err(backend)?;
        Ok(self
            .client
            .request(method, format!("{}{path}", self.url))
            .bearer_auth(issued.token)
            .header(ACCEPT, MANIFEST_TYPES))
    }

    /// The names the registry's catalogue lists under `prefix`.
    async fn names(&self, prefix: &str) -> Result<Vec<String>, RepositoryImagesError> {
        let mut names = Vec::new();
        let mut path = "/v2/_catalog?n=1000".to_owned();
        loop {
            let response = self.request(Method::GET, &path, &catalogue()).await?;
            if !response.status().is_success() {
                return Err(status(&response));
            }
            let following = next(&response);
            let body = response.bytes().await.map_err(transport)?;
            let page: Catalogue = serde_json::from_slice(&body).map_err(backend)?;
            names.extend(
                page.repositories
                    .into_iter()
                    .filter(|name| name.starts_with(prefix)),
            );
            let Some(after) = following else {
                return Ok(names);
            };
            path = format!("/v2/_catalog?n=1000&last={after}");
        }
    }

    /// Every tag of `name`; none where the registry does not know it.
    async fn tags(&self, name: &str) -> Result<Vec<String>, RepositoryImagesError> {
        let mut tags = Vec::new();
        let mut path = format!("/v2/{name}/tags/list?n=100");
        loop {
            let response = self.request(Method::GET, &path, &removal(name)).await?;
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

    /// Deletes the manifest `tag` of `name` points at.
    async fn delete(
        &self,
        name: &str,
        tag: &str,
        held: &NameHeld<'_>,
    ) -> Result<(), RepositoryImagesError> {
        let path = format!("/v2/{name}/manifests/{tag}");
        let found = self.request(Method::HEAD, &path, &removal(name)).await?;
        // Two tags of one manifest: deleting it through the first removed both.
        if found.status() == StatusCode::NOT_FOUND {
            return Ok(());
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
        let deletion = self
            .authorised(Method::DELETE, &path, &removal(name))
            .await?
            .timeout(DELETION_LIMIT);
        if held() <= DELETION_LIMIT {
            return Err(RepositoryImagesError::NotHeld);
        }
        let deleted = deletion.send().await.map_err(transport)?;
        if deleted.status().is_success() || deleted.status() == StatusCode::NOT_FOUND {
            return Ok(());
        }
        Err(status(&deleted))
    }
}

#[async_trait::async_trait]
impl RepositoryImages for DistributionImages {
    /// A manifest no tag points at is not listed by the API, so it stays until the registry's
    /// garbage collection.
    async fn purge_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        held: &NameHeld<'_>,
    ) -> Result<(), RepositoryImagesError> {
        for name in self.names(&format!("{organisation}/{repository}/")).await? {
            for tag in self.tags(&name).await? {
                self.delete(&name, &tag, held).await?;
            }
        }
        Ok(())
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
