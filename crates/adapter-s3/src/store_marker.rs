use std::fmt::Display;
use std::time::Duration;

use app::port::driven::organisation::ownership::{
    MarkVersion, Marked, OwnershipError, StoreMark, StoreMarker,
};
use reqwest::header::{ETAG, IF_MATCH, IF_NONE_MATCH};
use reqwest::{Client, StatusCode};
use rusty_s3::actions::ListObjectsV2;
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use serde::{Deserialize, Serialize};

use crate::object_store::{DEFAULT_EXPIRY, Timeouts};

/// The key of the mark: the one key of the `installation/` namespace (ADR 0088).
pub const MARK: &str = "installation/mark.json";

/// The mark as the bucket holds it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    installation: String,
    highest_repository: u64,
    /// 32 lowercase hexadecimal digits.
    stamp: String,
}

/// The mark of an installation in an S3-compatible bucket, at [`MARK`] (issue #468).
///
/// A mark is written with `If-None-Match: *` where there is none, and replaced with `If-Match` and
/// the tag read; a store that ignores those headers leaves the moment between the read and the
/// write open.
pub struct S3StoreMarker {
    bucket: Bucket,
    credentials: Credentials,
    client: Client,
    expiry: Duration,
    key: String,
}

fn failed(failure: impl Display) -> OwnershipError {
    OwnershipError(format!("the object store failed: {failure}"))
}

/// The request's failure without its URL, which carries the signature.
fn transport(failure: reqwest::Error) -> OwnershipError {
    failed(failure.without_url())
}

impl S3StoreMarker {
    /// The mark in `bucket` at `endpoint`.
    ///
    /// # Errors
    ///
    /// [`OwnershipError`] where `endpoint` is not an `http` or `https` URL or the HTTP client
    /// cannot be built.
    pub fn new(
        endpoint: &str,
        region: &str,
        bucket: &str,
        access_key: &str,
        secret_key: &str,
        timeouts: Timeouts,
    ) -> Result<Self, OwnershipError> {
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
            expiry: DEFAULT_EXPIRY,
            key: MARK.to_owned(),
        })
    }

    /// This mark at `key` in place of [`MARK`], as a check of the store's conditional writes
    /// keeps clear of the deployment's mark.
    #[must_use]
    pub fn with_key(mut self, key: &str) -> Self {
        key.clone_into(&mut self.key);
        self
    }

    /// Writes `mark`, on the condition the header `condition` names.
    async fn write(
        &self,
        mark: &StoreMark,
        condition: (reqwest::header::HeaderName, &str),
    ) -> Result<bool, OwnershipError> {
        let body = serde_json::to_vec(&Stored {
            installation: mark.installation.clone(),
            highest_repository: mark.highest_repository,
            stamp: mark.stamp.to_string(),
        })
        .map_err(failed)?;
        let url = self
            .bucket
            .put_object(Some(&self.credentials), &self.key)
            .sign(self.expiry);
        let (name, value) = condition;
        let response = self
            .client
            .put(url)
            .header(name, value)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(transport)?;
        match response.status() {
            // Written by another since it was read, as the condition caught.
            StatusCode::PRECONDITION_FAILED | StatusCode::CONFLICT => Ok(false),
            status if status.is_success() => Ok(true),
            status => Err(failed(format!(
                "writing {}: the store answered {status}",
                self.key
            ))),
        }
    }
}

#[async_trait::async_trait]
impl StoreMarker for S3StoreMarker {
    async fn read(&self) -> Result<Marked, OwnershipError> {
        let url = self
            .bucket
            .get_object(Some(&self.credentials), &self.key)
            .sign(self.expiry);
        let response = self.client.get(url).send().await.map_err(transport)?;
        match response.status() {
            StatusCode::NOT_FOUND => Ok(Marked::Absent),
            status if status.is_success() => {
                let Some(tag) = response
                    .headers()
                    .get(ETAG)
                    .and_then(|tag| tag.to_str().ok())
                    .map(str::to_owned)
                else {
                    return Ok(Marked::Unreadable(
                        "the store gave it no entity tag".to_owned(),
                    ));
                };
                let bytes = response.bytes().await.map_err(transport)?;
                let stored = match serde_json::from_slice::<Stored>(&bytes) {
                    Ok(stored) => stored,
                    Err(error) => {
                        return Ok(Marked::Unreadable(format!(
                            "{} is not a mark: {error}",
                            self.key
                        )));
                    }
                };
                Ok(match stored.stamp.parse() {
                    Ok(stamp) => Marked::Present(
                        StoreMark {
                            installation: stored.installation,
                            highest_repository: stored.highest_repository,
                            stamp,
                        },
                        MarkVersion(tag),
                    ),
                    Err(error) => {
                        Marked::Unreadable(format!("{} is not a mark: {error}", self.key))
                    }
                })
            }
            status => Err(failed(format!(
                "reading {}: the store answered {status}",
                self.key
            ))),
        }
    }

    async fn create(&self, mark: &StoreMark) -> Result<bool, OwnershipError> {
        self.write(mark, (IF_NONE_MATCH, "*")).await
    }

    async fn replace(
        &self,
        mark: &StoreMark,
        version: &MarkVersion,
    ) -> Result<bool, OwnershipError> {
        self.write(mark, (IF_MATCH, &version.0)).await
    }

    async fn holds_objects(&self) -> Result<bool, OwnershipError> {
        // Two keys at most: one of them may be the mark.
        let mut list = self.bucket.list_objects_v2(Some(&self.credentials));
        list.with_max_keys(2);
        let url = list.sign(self.expiry);
        let response = self.client.get(url).send().await.map_err(transport)?;
        let status = response.status();
        if !status.is_success() {
            return Err(failed(format!(
                "listing the bucket: the store answered {status}"
            )));
        }
        let listed = ListObjectsV2::parse_response(&response.text().await.map_err(transport)?)
            .map_err(failed)?;
        Ok(listed.contents.iter().any(|object| object.key != self.key))
    }
}
