//! The images zot holds under a repository, as the repository's purge removes them.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::registry::image::ImageAction;
use app::port::driven::registry::registry_token_issuance::{GrantedEntry, RegistryTokenIssuance};
use app::port::driven::registry::repository_images::{
    NameHeld, RepositoryImages, RepositoryImagesError,
};
use reqwest::header::LINK;
use reqwest::{Client, Method, Response, StatusCode};
use serde::Deserialize;

use crate::layout::{LAYOUTS, Layouts, Manifest, Store};

/// Whom the tokens name.
const SUBJECT: &str = "codehub-purge";
/// The longest a deletion may take, from its connection to the end of its answer.
const DELETION_LIMIT: Duration = Duration::from_secs(60);
/// How long a token lasts, in seconds. Each deletion carries one of its own.
const TOKEN_LIFETIME: i64 = 300;

/// Where zot is, what it accepts, and where it stores.
pub struct Settings<'a> {
    /// The URL of zot's HTTP API.
    pub url: &'a str,
    /// zot's service name, the `aud` of its tokens.
    pub service: String,
    /// Signs the tokens, which are handed to zot alone.
    pub issuance: Arc<dyn RegistryTokenIssuance>,
    /// The bucket zot stores in, whose layouts list the manifests.
    pub store: Store<'a>,
    /// The most time to establish a connection.
    pub connect: Duration,
    /// The most time to wait for a response and for each next byte of it.
    pub read: Duration,
    /// The TLS that calls to zot alone use, as SPIFFE mTLS (ADR 0093, issue #436): presenting
    /// this process's SVID and taking only zot's; the default TLS where none is given. Where one
    /// is given, `url` must be an `https` one.
    pub tls: Option<rustls::ClientConfig>,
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

/// The images of a zot registry.
pub struct ZotImages {
    url: String,
    service: String,
    issuance: Arc<dyn RegistryTokenIssuance>,
    client: Client,
    layouts: Layouts,
}

#[derive(Deserialize)]
struct Catalogue {
    repositories: Vec<String>,
}

/// What became of one deletion.
enum Deletion {
    /// The manifest is gone, by this deletion or an earlier one.
    Done,
    /// zot refused it while an index lists the manifest.
    Listed,
}

fn backend(failure: impl fmt::Display) -> RepositoryImagesError {
    RepositoryImagesError::Backend(failure.to_string())
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

fn status(response: &Response) -> RepositoryImagesError {
    backend(format!("the registry answered {}", response.status()))
}

/// The `last` of the next page a `Link` header names, `<url?n=…&last=…>; rel="next"`.
fn next(response: &Response) -> Option<String> {
    last(response.headers().get(LINK)?.to_str().ok()?)
}

fn last(link: &str) -> Option<String> {
    let (_, query) = link.split_once('<')?.1.split_once('>')?.0.split_once('?')?;
    let value = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("last="))?;
    // A name holds `/`, which a registry may percent-encode; a name holds no other encoded byte.
    Some(value.replace("%2F", "/").replace("%2f", "/"))
}

/// What reading the catalogue takes: zot asks it for a repository scope with no name.
fn catalogue() -> GrantedEntry {
    GrantedEntry {
        kind: "repository".to_owned(),
        name: String::new(),
        actions: vec![ImageAction::Pull],
    }
}

/// What deleting the manifests of `name` takes.
fn removal(name: &str) -> GrantedEntry {
    GrantedEntry {
        kind: "repository".to_owned(),
        name: name.to_owned(),
        actions: vec![ImageAction::Delete],
    }
}

impl ZotImages {
    /// The images of the registry `settings` names.
    ///
    /// # Errors
    ///
    /// [`InvalidSettings`] where the registry's or the object store's URL is not an `http` or
    /// `https` one, or not an `https` one where `tls` is given, or the HTTP client cannot be
    /// built.
    pub fn new(settings: Settings<'_>) -> Result<Self, InvalidSettings> {
        let url = reqwest::Url::parse(settings.url)
            .map_err(|error| InvalidSettings(format!("the registry's URL: {error}")))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(InvalidSettings(
                "the registry's URL is not an http or https one".to_owned(),
            ));
        }
        let plain = || {
            Client::builder()
                .connect_timeout(settings.connect)
                .read_timeout(settings.read)
        };
        let built = |builder: reqwest::ClientBuilder| {
            builder
                .build()
                .map_err(|error| InvalidSettings(error.to_string()))
        };
        // The object store is called with the default TLS whatever zot is called with.
        let layouts = Layouts::new(&settings.store, built(plain())?).map_err(InvalidSettings)?;
        let client = match settings.tls {
            None => built(plain())?,
            Some(tls) => {
                if url.scheme() != "https" {
                    return Err(InvalidSettings(
                        "the registry's URL is not an https one, as calling it over SPIFFE mTLS \
                         needs"
                            .to_owned(),
                    ));
                }
                // A redirect to plain HTTP would send the call with no SVID and no check of zot's.
                built(plain().tls_backend_preconfigured(tls).https_only(true))?
            }
        };
        Ok(Self {
            url: settings.url.trim_end_matches('/').to_owned(),
            service: settings.service,
            issuance: settings.issuance,
            client,
            layouts,
        })
    }

    /// A request of `method` on `path`, carrying a token for `granted`, not sent yet.
    async fn authorised(
        &self,
        method: Method,
        path: &str,
        granted: &GrantedEntry,
    ) -> Result<reqwest::RequestBuilder, RepositoryImagesError> {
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
            .bearer_auth(issued.token))
    }

    /// The names the registry's catalogue lists under `prefix`.
    async fn names(&self, prefix: &str) -> Result<Vec<String>, RepositoryImagesError> {
        let mut names = Vec::new();
        let mut path = "/v2/_catalog?n=1000".to_owned();
        loop {
            let response = self
                .authorised(Method::GET, &path, &catalogue())
                .await?
                .send()
                .await
                .map_err(|failure| backend(failure.without_url()))?;
            if !response.status().is_success() {
                return Err(status(&response));
            }
            let following = next(&response);
            let body = response
                .bytes()
                .await
                .map_err(|failure| backend(failure.without_url()))?;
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

    /// Deletes the manifest `digest` of `name`.
    async fn delete(
        &self,
        name: &str,
        digest: &str,
        held: &NameHeld<'_>,
    ) -> Result<Deletion, RepositoryImagesError> {
        let path = format!("/v2/{name}/manifests/{digest}");
        let deletion = self
            .authorised(Method::DELETE, &path, &removal(name))
            .await?
            .timeout(DELETION_LIMIT);
        if held().await <= DELETION_LIMIT {
            return Err(RepositoryImagesError::NotHeld);
        }
        let deleted = deletion
            .send()
            .await
            .map_err(|failure| backend(failure.without_url()))?;
        match deleted.status() {
            status if status.is_success() || status == StatusCode::NOT_FOUND => Ok(Deletion::Done),
            StatusCode::METHOD_NOT_ALLOWED => Ok(Deletion::Listed),
            status => Err(backend(format!(
                "the registry answered {status} to deleting {digest} of {name}"
            ))),
        }
    }

    /// Deletes every manifest of `name`, and again what zot refused while an index still listed
    /// it, until a round deletes nothing more. A name the catalogue lists has a layout,
    /// and one without is a zot that no longer keeps it where it is read.
    async fn purge_name(
        &self,
        name: &str,
        held: &NameHeld<'_>,
    ) -> Result<(), RepositoryImagesError> {
        let mut left: Vec<Manifest> = self
            .layouts
            .manifests(name)
            .await
            .map_err(backend)?
            .ok_or_else(|| {
                backend(format!(
                    "the registry lists {name} and keeps no layout of it under {LAYOUTS}/"
                ))
            })?;
        while !left.is_empty() {
            let mut listed = Vec::new();
            for manifest in &left {
                match self.delete(name, &manifest.digest, held).await? {
                    Deletion::Done => {}
                    Deletion::Listed => listed.push(manifest.clone()),
                }
            }
            if listed.len() == left.len() {
                return Err(backend(format!(
                    "the registry refused to delete {} manifests of {name} while an index lists \
                     them",
                    listed.len()
                )));
            }
            left = listed;
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl RepositoryImages for ZotImages {
    async fn purge_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        held: &NameHeld<'_>,
    ) -> Result<(), RepositoryImagesError> {
        for name in self.names(&format!("{organisation}/{repository}/")).await? {
            self.purge_name(&name, held).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_page_a_link_header_names() {
        let link = "</v2/_catalog?n=1000&last=acme/widget/app>; rel=\"next\"";
        assert_eq!(last(link).as_deref(), Some("acme/widget/app"));
        let encoded = "</v2/_catalog?last=acme%2Fwidget%2Fapp&n=1000>; rel=\"next\"";
        assert_eq!(last(encoded).as_deref(), Some("acme/widget/app"));
        assert_eq!(last("</v2/_catalog?n=1000>; rel=\"next\""), None);
    }
}
