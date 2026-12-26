use std::fmt::Display;
use std::time::Duration;

use app::domain::organisation::repository::RepositoryId;
use app::domain::registry::package::TarballDigest;
use app::port::driven::registry::package_tarballs::{PackageTarballs, PackageTarballsError};
use reqwest::{Client, StatusCode};
use rusty_s3::actions::{DeleteObjectsResponse, ListObjectsV2, ObjectIdentifier};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};

use crate::object_store::{DEFAULT_EXPIRY, Timeouts};

/// The namespace of npm packages in the bucket, which other formats share (ADR 0088).
const NPM: &str = "npm";

/// The most tarballs one removal takes, which is the most S3 takes in one request.
const REMOVAL_BATCH: &str = "1000";

/// Package tarballs in one bucket of an S3-compatible store, each under
/// `npm/<repository id>/<sha512 hex>.tgz` (ADR 0109). A key holds one set of bytes, so a tarball
/// written twice is written alike.
pub struct S3PackageTarballs {
    bucket: Bucket,
    credentials: Credentials,
    client: Client,
    expiry: Duration,
}

fn backend(failure: impl Display) -> PackageTarballsError {
    PackageTarballsError::Backend(failure.to_string())
}

/// The request's failure without its URL, which carries the signature.
fn transport(failure: reqwest::Error) -> PackageTarballsError {
    backend(failure.without_url())
}

impl S3PackageTarballs {
    /// The tarballs in `bucket` at `endpoint`.
    ///
    /// # Errors
    ///
    /// [`PackageTarballsError::Backend`] where `endpoint` is not an `http` or `https` URL or the
    /// HTTP client cannot be built.
    pub fn new(
        endpoint: &str,
        region: &str,
        bucket: &str,
        access_key: &str,
        secret_key: &str,
        timeouts: Timeouts,
    ) -> Result<Self, PackageTarballsError> {
        let bucket = Bucket::new(
            endpoint.parse().map_err(backend)?,
            UrlStyle::Path,
            bucket.to_owned(),
            region.to_owned(),
        )
        .map_err(backend)?;
        let client = Client::builder()
            .connect_timeout(timeouts.connect)
            .read_timeout(timeouts.read)
            .build()
            .map_err(backend)?;
        Ok(Self {
            bucket,
            credentials: Credentials::new(access_key, secret_key),
            client,
            expiry: DEFAULT_EXPIRY,
        })
    }

    /// What every key of the repository's tarballs starts with, and no other key does.
    fn prefix(repository: RepositoryId) -> String {
        format!("{NPM}/{repository}/")
    }

    fn key(repository: RepositoryId, digest: &TarballDigest) -> String {
        format!("{}{}.tgz", Self::prefix(repository), digest.hex())
    }
}

#[async_trait::async_trait]
impl PackageTarballs for S3PackageTarballs {
    async fn put(
        &self,
        repository: RepositoryId,
        digest: &TarballDigest,
        bytes: Vec<u8>,
    ) -> Result<(), PackageTarballsError> {
        let key = Self::key(repository, digest);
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
            Err(backend(format!(
                "writing {key}: the store answered {status}"
            )))
        }
    }

    async fn get(
        &self,
        repository: RepositoryId,
        digest: &TarballDigest,
    ) -> Result<Vec<u8>, PackageTarballsError> {
        let key = Self::key(repository, digest);
        let url = self
            .bucket
            .get_object(Some(&self.credentials), &key)
            .sign(self.expiry);
        let response = self.client.get(url).send().await.map_err(transport)?;
        match response.status() {
            StatusCode::NOT_FOUND => Err(PackageTarballsError::NotFound),
            status if status.is_success() => {
                Ok(response.bytes().await.map_err(transport)?.to_vec())
            }
            status => Err(backend(format!(
                "reading {key}: the store answered {status}"
            ))),
        }
    }

    async fn remove_batch(&self, repository: RepositoryId) -> Result<u64, PackageTarballsError> {
        let mut list = self.bucket.list_objects_v2(Some(&self.credentials));
        list.with_prefix(Self::prefix(repository));
        list.query_mut().insert("max-keys", REMOVAL_BATCH);
        let url = list.sign(self.expiry);
        let listed = self.client.get(url).send().await.map_err(transport)?;
        if !listed.status().is_success() {
            return Err(backend(format!("the store answered {}", listed.status())));
        }
        let listed = listed.text().await.map_err(transport)?;
        let listed = ListObjectsV2::parse_response(&listed).map_err(backend)?;
        let tarballs: Vec<ObjectIdentifier> = listed
            .contents
            .into_iter()
            .map(|object| ObjectIdentifier::new(object.key))
            .collect();
        if tarballs.is_empty() {
            return Ok(0);
        }
        let count = u64::try_from(tarballs.len()).map_err(backend)?;
        let mut delete = self
            .bucket
            .delete_objects(Some(&self.credentials), tarballs.iter());
        delete.set_quiet(true);
        let url = delete.sign(self.expiry);
        let (request, md5) = delete.body_with_md5();
        let removed = self
            .client
            .post(url)
            .header("content-md5", md5)
            .body(request)
            .send()
            .await
            .map_err(transport)?;
        if !removed.status().is_success() {
            return Err(backend(format!("the store answered {}", removed.status())));
        }
        let removed = removed.text().await.map_err(transport)?;
        let removed = DeleteObjectsResponse::parse(&removed).map_err(backend)?;
        match removed.errors.first() {
            Some(error) => Err(backend(format!(
                "the store did not remove {}: {}",
                error.key, error.code
            ))),
            None => Ok(count),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_a_tarball_under_the_npm_namespace_its_repository_and_hex_digest() {
        let digest = TarballDigest::of(b"abc");
        let key = S3PackageTarballs::key(RepositoryId::new(7), &digest);
        assert_eq!(key, format!("npm/7/{}.tgz", digest.hex()));
        assert!(key.starts_with(&S3PackageTarballs::prefix(RepositoryId::new(7))));
        // The prefix of one repository is no prefix of another's.
        assert!(!key.starts_with(&S3PackageTarballs::prefix(RepositoryId::new(70))));
        assert!(
            !S3PackageTarballs::prefix(RepositoryId::new(70))
                .starts_with(&S3PackageTarballs::prefix(RepositoryId::new(7)))
        );
    }
}
