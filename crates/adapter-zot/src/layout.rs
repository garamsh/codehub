//! The OCI image layouts zot keeps in the bucket: the manifests a name's `index.json` lists.

use std::fmt::Display;
use std::time::Duration;

use reqwest::{Client, StatusCode};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use serde::Deserialize;

/// Where zot keeps its layouts in the bucket, under `oci/`, the namespace of OCI images
/// (ADR 0088). zot's `storageDriver.rootdirectory` is `/oci`, which zot's S3 store puts before
/// every path it hands its S3 driver, and the driver puts before every key again, so a name's
/// layout is under `oci/oci/<name>/` (zot v2.1.24, `pkg/storage/storage.go`, `RootDir`).
pub(crate) const LAYOUTS: &str = "oci/oci";

/// How long a signed request to the bucket stays valid.
const SIGNATURE: Duration = Duration::from_secs(60);

/// The media types of an index, which lists other manifests.
const INDEX_TYPES: [&str; 2] = [
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
];

/// The bucket zot stores in, and the credentials it is read with.
pub struct Store<'a> {
    /// The URL of the S3-compatible object store.
    pub endpoint: &'a str,
    /// The object store's region.
    pub region: &'a str,
    /// The bucket, under whose `oci/` zot keeps its layouts.
    pub bucket: &'a str,
    /// The access key the bucket is read with.
    pub access_key: &'a str,
    /// The secret key the bucket is read with.
    pub secret_key: &'a str,
}

/// A manifest a name's index lists.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Manifest {
    /// Its digest, which the registry deletes it by.
    pub(crate) digest: String,
    /// Whether it is an index, which zot refuses to outlive the manifests it lists.
    pub(crate) index: bool,
}

#[derive(Deserialize)]
struct Index {
    #[serde(default)]
    manifests: Vec<Descriptor>,
}

#[derive(Deserialize)]
struct Descriptor {
    #[serde(rename = "mediaType", default)]
    media_type: String,
    digest: String,
}

/// The layouts in the bucket.
pub(crate) struct Layouts {
    bucket: Bucket,
    credentials: Credentials,
    client: Client,
}

fn failed(failure: impl Display) -> String {
    failure.to_string()
}

/// The request's failure without its URL, which carries the signature.
fn transport(failure: reqwest::Error) -> String {
    failure.without_url().to_string()
}

/// The manifests an `index.json` lists, each once.
fn manifests(index: &[u8]) -> Result<Vec<Manifest>, String> {
    let index: Index = serde_json::from_slice(index).map_err(failed)?;
    let mut listed: Vec<Manifest> = Vec::new();
    for descriptor in index.manifests {
        if listed
            .iter()
            .all(|manifest| manifest.digest != descriptor.digest)
        {
            listed.push(Manifest {
                index: INDEX_TYPES.contains(&descriptor.media_type.as_str()),
                digest: descriptor.digest,
            });
        }
    }
    Ok(listed)
}

impl Layouts {
    /// The layouts of the bucket `store` names, read through `client`.
    pub(crate) fn new(store: &Store<'_>, client: Client) -> Result<Self, String> {
        let bucket = Bucket::new(
            store
                .endpoint
                .parse()
                .map_err(|error| format!("the object store's URL: {error}"))?,
            UrlStyle::Path,
            store.bucket.to_owned(),
            store.region.to_owned(),
        )
        .map_err(failed)?;
        Ok(Self {
            bucket,
            credentials: Credentials::new(store.access_key, store.secret_key),
            client,
        })
    }

    /// The manifests the layout of `name` lists, tagged or not, or `None` where it has no layout.
    pub(crate) async fn manifests(&self, name: &str) -> Result<Option<Vec<Manifest>>, String> {
        let key = format!("{LAYOUTS}/{name}/index.json");
        let url = self
            .bucket
            .get_object(Some(&self.credentials), &key)
            .sign(SIGNATURE);
        let response = self.client.get(url).send().await.map_err(transport)?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let status = response.status();
        if !status.is_success() {
            return Err(format!("reading {key}: the store answered {status}"));
        }
        manifests(&response.bytes().await.map_err(transport)?).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_each_manifest_once_and_marks_the_indexes() {
        let index = br#"{"schemaVersion": 2, "manifests": [
            {"mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": "sha256:a",
             "annotations": {"org.opencontainers.image.ref.name": "1"}},
            {"mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": "sha256:a",
             "annotations": {"org.opencontainers.image.ref.name": "latest"}},
            {"mediaType": "application/vnd.oci.image.index.v1+json", "digest": "sha256:b"},
            {"mediaType": "application/vnd.docker.distribution.manifest.list.v2+json",
             "digest": "sha256:c"},
            {"mediaType": "application/vnd.docker.distribution.manifest.v2+json",
             "digest": "sha256:d"}
        ]}"#;
        let manifest = |digest: &str, index| Manifest {
            digest: digest.to_owned(),
            index,
        };
        assert_eq!(
            manifests(index).unwrap(),
            [
                manifest("sha256:a", false),
                manifest("sha256:b", true),
                manifest("sha256:c", true),
                manifest("sha256:d", false),
            ]
        );
        assert_eq!(manifests(br#"{"schemaVersion": 2}"#).unwrap(), []);
    }
}
