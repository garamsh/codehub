use std::fmt::Display;
use std::time::Duration;

use app::port::driven::tenancy::bundle_store::{BundleFile, BundleStore, BundleStoreError};
use reqwest::{Client, StatusCode};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};

use crate::object_store::{DEFAULT_EXPIRY, Timeouts};

/// The namespace of bundle layouts in the bucket, which other formats share (ADR 0088).
const BUNDLES: &str = "bundles";

/// A bundle layout under `bundles/<prefix>` of an S3-compatible bucket, each file a key.
///
/// A file is sent in one `PUT`, which replaces it whole.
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
        if self.prefix.is_empty() {
            format!("{BUNDLES}/{name}")
        } else {
            format!("{BUNDLES}/{}/{name}", self.prefix)
        }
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
