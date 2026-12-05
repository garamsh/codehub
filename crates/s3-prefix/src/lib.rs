//! Removal of the objects under a prefix of an S3 bucket, a bounded number at a time.

use std::fmt;
use std::time::Duration;

use reqwest::{Client, Response};
use rusty_s3::actions::{DeleteObjectsResponse, ListObjectsV2, ObjectIdentifier};
use rusty_s3::{Bucket, Credentials, S3Action};

/// The most objects one call removes, which is the most S3 takes in one request.
const BATCH: &str = "1000";

/// Why a batch was not removed.
#[derive(Debug)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

fn failed(failure: impl fmt::Display) -> Error {
    Error(failure.to_string())
}

/// The request's failure without its URL, which carries the signature.
fn transport(failure: reqwest::Error) -> Error {
    failed(failure.without_url())
}

async fn body(response: Response) -> Result<String, Error> {
    if !response.status().is_success() {
        return Err(failed(format!("the store answered {}", response.status())));
    }
    response.text().await.map_err(transport)
}

/// Removes up to 1000 objects whose key starts with `prefix` and returns how many; 0 once none
/// is left. Requests are signed with `credentials` and stay valid for `expiry`.
///
/// # Errors
///
/// [`Error`] where the store did not answer, or did not remove an object it listed.
pub async fn remove_batch(
    client: &Client,
    bucket: &Bucket,
    credentials: &Credentials,
    prefix: &str,
    expiry: Duration,
) -> Result<u64, Error> {
    let mut list = bucket.list_objects_v2(Some(credentials));
    list.with_prefix(prefix);
    list.query_mut().insert("max-keys", BATCH);
    let url = list.sign(expiry);
    let listed = client.get(url).send().await.map_err(transport)?;
    let listed = ListObjectsV2::parse_response(&body(listed).await?).map_err(failed)?;
    let objects: Vec<ObjectIdentifier> = listed
        .contents
        .into_iter()
        .map(|object| ObjectIdentifier::new(object.key))
        .collect();
    if objects.is_empty() {
        return Ok(0);
    }
    let count = u64::try_from(objects.len()).map_err(failed)?;
    let mut delete = bucket.delete_objects(Some(credentials), objects.iter());
    delete.set_quiet(true);
    let url = delete.sign(expiry);
    let (request, md5) = delete.body_with_md5();
    let removed = client
        .post(url)
        .header("content-md5", md5)
        .body(request)
        .send()
        .await
        .map_err(transport)?;
    let removed = DeleteObjectsResponse::parse(&body(removed).await?).map_err(failed)?;
    match removed.errors.first() {
        Some(error) => Err(failed(format!(
            "the store did not remove {}: {}",
            error.key, error.code
        ))),
        None => Ok(count),
    }
}
