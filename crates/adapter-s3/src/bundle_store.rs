use std::fmt::Display;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::port::driven::organisation::bundle_store::{
    BundleDestination, BundleFile, BundleStore, BundleStoreError, StoredBlob,
};
use reqwest::header::{ETAG, IF_MATCH, IF_NONE_MATCH};
use reqwest::{Client, StatusCode};
use rusty_s3::actions::ListObjectsV2;
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::object_store::{DEFAULT_EXPIRY, Timeouts};

/// The namespace of bundle layouts in the bucket, which other formats share (ADR 0088).
const BUNDLES: &str = "bundles";

/// A bundle layout under `bundles/<prefix>` of an S3-compatible bucket, each file a key.
///
/// A file is sent in one `PUT`, which replaces it whole. A conditional write reads the key and
/// compares, then sends `If-Match` with the tag read, or `If-None-Match: *` where there was none;
/// a store that ignores those headers leaves the moment between the read and the write open.
pub struct S3BundleStore {
    bucket: Bucket,
    credentials: Credentials,
    client: Client,
    prefix: String,
    expiry: Duration,
}

fn failed(failure: impl Display) -> BundleStoreError {
    BundleStoreError(failure.to_string())
}

/// The request's failure without its URL, which carries the signature.
fn transport(failure: reqwest::Error) -> BundleStoreError {
    failed(failure.without_url())
}

impl S3BundleStore {
    /// The layout under `bundles/<prefix>`, where `prefix` may be empty, of `bucket` at `endpoint`.
    ///
    /// # Errors
    ///
    /// [`BundleStoreError`] where `endpoint` is not an `http` or `https` URL or the HTTP client
    /// cannot be built.
    pub fn new(
        endpoint: &str,
        region: &str,
        bucket: &str,
        prefix: &str,
        access_key: &str,
        secret_key: &str,
        timeouts: Timeouts,
    ) -> Result<Self, BundleStoreError> {
        let bucket = Bucket::new(
            endpoint.parse().map_err(failed)?,
            UrlStyle::Path,
            bucket.to_owned(),
            region.to_owned(),
        )
        .map_err(failed)?;
        let client = Client::builder()
            .connect_timeout(timeouts.connect)
            .read_timeout(timeouts.read)
            .build()
            .map_err(failed)?;
        Ok(Self {
            bucket,
            credentials: Credentials::new(access_key, secret_key),
            client,
            prefix: prefix.trim_matches('/').to_owned(),
            expiry: DEFAULT_EXPIRY,
        })
    }

    /// The key prefix every file of the layout is under, with its trailing slash.
    fn root(&self) -> String {
        if self.prefix.is_empty() {
            format!("{BUNDLES}/")
        } else {
            format!("{BUNDLES}/{}/", self.prefix)
        }
    }

    fn key(&self, file: BundleFile) -> String {
        let name = match file {
            BundleFile::Marker => "oci-layout".to_owned(),
            BundleFile::Index => "index.json".to_owned(),
            BundleFile::Blob(digest) => {
                let digest = digest.to_string();
                let hex = digest.strip_prefix("sha256:").unwrap_or(&digest);
                format!("blobs/sha256/{hex}")
            }
        };
        format!("{}{name}", self.root())
    }
}

#[async_trait::async_trait]
impl BundleStore for S3BundleStore {
    async fn read(&self, file: BundleFile) -> Result<Option<Vec<u8>>, BundleStoreError> {
        let key = self.key(file);
        let url = self
            .bucket
            .get_object(Some(&self.credentials), &key)
            .sign(self.expiry);
        let response = self.client.get(url).send().await.map_err(transport)?;
        match response.status() {
            StatusCode::NOT_FOUND => Ok(None),
            status if status.is_success() => {
                Ok(Some(response.bytes().await.map_err(transport)?.to_vec()))
            }
            status => Err(failed(format!(
                "reading {key}: the store answered {status}"
            ))),
        }
    }

    async fn write(&self, file: BundleFile, bytes: Vec<u8>) -> Result<(), BundleStoreError> {
        let key = self.key(file);
        let url = self
            .bucket
            .put_object(Some(&self.credentials), &key)
            .sign(self.expiry);
        let response = self
            .client
            .put(url)
            .body(bytes)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(failed(format!(
                "writing {key}: the store answered {status}"
            )))
        }
    }

    async fn replace(
        &self,
        file: BundleFile,
        expected: Option<&[u8]>,
        bytes: Vec<u8>,
    ) -> Result<bool, BundleStoreError> {
        let key = self.key(file);
        let url = self
            .bucket
            .get_object(Some(&self.credentials), &key)
            .sign(self.expiry);
        let response = self.client.get(url).send().await.map_err(transport)?;
        let (held, tag) = match response.status() {
            StatusCode::NOT_FOUND => (None, None),
            status if status.is_success() => {
                let tag = response.headers().get(ETAG).cloned();
                (
                    Some(response.bytes().await.map_err(transport)?.to_vec()),
                    tag,
                )
            }
            status => {
                return Err(failed(format!(
                    "reading {key}: the store answered {status}"
                )));
            }
        };
        if held.as_deref() != expected {
            return Ok(false);
        }
        let url = self
            .bucket
            .put_object(Some(&self.credentials), &key)
            .sign(self.expiry);
        let request = self.client.put(url).body(bytes);
        let request = match (&held, tag) {
            (None, _) => request.header(IF_NONE_MATCH, "*"),
            (Some(_), Some(tag)) => request.header(IF_MATCH, tag),
            // A store that gave no tag is compared with only.
            (Some(_), None) => request,
        };
        let response = request.send().await.map_err(transport)?;
        match response.status() {
            // Written by another since it was read, as the condition caught.
            StatusCode::PRECONDITION_FAILED | StatusCode::CONFLICT => Ok(false),
            status if status.is_success() => Ok(true),
            status => Err(failed(format!(
                "writing {key}: the store answered {status}"
            ))),
        }
    }

    async fn blobs(&self) -> Result<Vec<StoredBlob>, BundleStoreError> {
        let blobs = format!("{}blobs/sha256/", self.root());
        let mut found = Vec::new();
        let mut next: Option<String> = None;
        loop {
            let mut list = self.bucket.list_objects_v2(Some(&self.credentials));
            list.with_prefix(blobs.as_str());
            if let Some(token) = &next {
                list.with_continuation_token(token.as_str());
            }
            let url = list.sign(self.expiry);
            let response = self.client.get(url).send().await.map_err(transport)?;
            let status = response.status();
            if !status.is_success() {
                return Err(failed(format!(
                    "listing {blobs}: the store answered {status}"
                )));
            }
            let listed = ListObjectsV2::parse_response(&response.text().await.map_err(transport)?)
                .map_err(failed)?;
            for object in listed.contents {
                // A key that is not a digest is no blob of the layout, and is left alone.
                if let Some(hex) = object.key.strip_prefix(&blobs)
                    && let Ok(digest) = Address::from_str(&format!("sha256:{hex}"))
                {
                    // A blob whose time is not told is taken as just written, so it is kept.
                    let written = object
                        .last_modified
                        .as_deref()
                        .and_then(|at| OffsetDateTime::parse(at, &Rfc3339).ok())
                        .map_or(i64::MAX, OffsetDateTime::unix_timestamp);
                    found.push(StoredBlob { digest, written });
                }
            }
            match listed.next_continuation_token {
                Some(token) => next = Some(token),
                None => return Ok(found),
            }
        }
    }

    async fn remove(&self, file: BundleFile) -> Result<(), BundleStoreError> {
        let key = self.key(file);
        let url = self
            .bucket
            .delete_object(Some(&self.credentials), &key)
            .sign(self.expiry);
        let response = self.client.delete(url).send().await.map_err(transport)?;
        let status = response.status();
        // S3 answers 204 whether or not the key was there; some stores answer 404 where not.
        if status.is_success() || status == StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(failed(format!(
                "removing {key}: the store answered {status}"
            )))
        }
    }
}

/// Backup layouts under `bundles/<prefix>/<repository id>/` of one bucket.
pub struct S3BundleDestination {
    endpoint: String,
    region: String,
    bucket: String,
    prefix: String,
    access_key: String,
    secret_key: String,
    timeouts: Timeouts,
}

impl S3BundleDestination {
    /// The layouts under `bundles/<prefix>` of `bucket` at `endpoint`.
    ///
    /// # Errors
    ///
    /// [`BundleStoreError`] where a layout's store cannot be built from these settings.
    pub fn new(
        endpoint: &str,
        region: &str,
        bucket: &str,
        prefix: &str,
        access_key: &str,
        secret_key: &str,
        timeouts: Timeouts,
    ) -> Result<Self, BundleStoreError> {
        let destination = Self {
            endpoint: endpoint.to_owned(),
            region: region.to_owned(),
            bucket: bucket.to_owned(),
            prefix: prefix.trim_matches('/').to_owned(),
            access_key: access_key.to_owned(),
            secret_key: secret_key.to_owned(),
            timeouts,
        };
        // Built once here, so that a layout is never refused later.
        destination.store(RepositoryId::new(0))?;
        Ok(destination)
    }

    fn store(&self, repository: RepositoryId) -> Result<S3BundleStore, BundleStoreError> {
        let id = repository.value();
        let prefix = if self.prefix.is_empty() {
            id.to_string()
        } else {
            format!("{}/{id}", self.prefix)
        };
        S3BundleStore::new(
            &self.endpoint,
            &self.region,
            &self.bucket,
            &prefix,
            &self.access_key,
            &self.secret_key,
            self.timeouts,
        )
    }
}

impl BundleDestination for S3BundleDestination {
    fn layout(&self, repository: RepositoryId) -> Arc<dyn BundleStore> {
        match self.store(repository) {
            Ok(store) => Arc::new(store),
            Err(error) => Arc::new(Refused(error)),
        }
    }
}

/// A layout whose store could not be built; every call fails with why.
struct Refused(BundleStoreError);

#[async_trait::async_trait]
impl BundleStore for Refused {
    async fn read(&self, _: BundleFile) -> Result<Option<Vec<u8>>, BundleStoreError> {
        Err(self.0.clone())
    }

    async fn write(&self, _: BundleFile, _: Vec<u8>) -> Result<(), BundleStoreError> {
        Err(self.0.clone())
    }

    async fn replace(
        &self,
        _: BundleFile,
        _: Option<&[u8]>,
        _: Vec<u8>,
    ) -> Result<bool, BundleStoreError> {
        Err(self.0.clone())
    }

    async fn blobs(&self) -> Result<Vec<StoredBlob>, BundleStoreError> {
        Err(self.0.clone())
    }

    async fn remove(&self, _: BundleFile) -> Result<(), BundleStoreError> {
        Err(self.0.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_a_layout_under_the_bundles_namespace_and_its_prefix() {
        let store = |prefix| {
            S3BundleStore::new(
                "http://objects.example",
                "region",
                "bucket",
                prefix,
                "access",
                "secret",
                Timeouts {
                    connect: Duration::from_secs(1),
                    read: Duration::from_secs(1),
                },
            )
            .unwrap()
        };
        assert_eq!(store("").key(BundleFile::Index), "bundles/index.json");
        assert_eq!(
            store("/a/b/").key(BundleFile::Marker),
            "bundles/a/b/oci-layout"
        );
    }
}
