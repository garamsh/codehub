use std::fmt::Display;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::upload::UploadId;
use app::port::driven::store::incoming_uploads::{IncomingUploads, IncomingUploadsError};
use app::port::driven::store::object_store::{
    Grant, GrantMethod, Holder, ObjectStore, ObjectStoreError, Written,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use reqwest::header::CONTENT_LENGTH;
use reqwest::{Client, Response, StatusCode};
use rusty_s3::actions::{DeleteObjectsResponse, ListObjectsV2, ObjectIdentifier};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};

/// How long a grant lasts unless [`S3ObjectStore::with_expiry`] says otherwise.
pub const DEFAULT_EXPIRY: Duration = Duration::from_secs(15 * 60);

/// The largest object S3 accepts in one `PUT`, in bytes (5 GB, ADR 0023).
pub const SINGLE_PUT_LIMIT: u64 = 5 * 1024 * 1024 * 1024;

/// How long a request to the store may take.
#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    /// The most time to establish the connection.
    pub connect: Duration,
    /// The most time to wait for the response to start and, once it has, for each next byte of it.
    /// A transfer as a whole has no bound, since an object may be a gibibyte.
    pub read: Duration,
}

/// The namespace of source objects in the bucket, which other formats share (ADR 0088).
const OBJECTS: &str = "objects";

/// The namespace of uploads not yet accepted, each under its own id (ADR 0113).
const INCOMING: &str = "incoming";

/// The most objects one removal takes, which is the most S3 takes in one request.
const REMOVAL_BATCH: &str = "1000";

/// Objects in one bucket of an S3-compatible store, each under
/// `objects/<repository id>/<sha256 hex>`, and uploads not yet accepted, each under
/// `incoming/<repository id>/<upload id>`. The store addresses the bucket by path.
pub struct S3ObjectStore {
    bucket: Bucket,
    /// Where clients outside the server's network reach the bucket, where it has such an address
    /// (issue #495); grants for [`Holder::Client`] are signed for it.
    public: Option<Outside>,
    credentials: Credentials,
    client: Client,
    expiry: Duration,
    max_upload_size: u64,
}

/// The bucket at the address clients outside the server's network reach, and the keys their grants
/// are signed with.
struct Outside {
    bucket: Bucket,
    /// Keys narrower than the store's own, which may only read `objects/` and write `incoming/`,
    /// where the store was given them (issue #606); the store's own keys otherwise.
    credentials: Option<Credentials>,
}

fn backend(failure: impl Display) -> ObjectStoreError {
    ObjectStoreError::Backend(failure.to_string())
}

/// The request's failure without its URL, which carries the signature.
fn transport(failure: reqwest::Error) -> ObjectStoreError {
    backend(failure.without_url())
}

fn status(response: &Response) -> ObjectStoreError {
    backend(format!("the store answered {}", response.status()))
}

/// The text of a successful answer.
async fn body(response: Response) -> Result<String, ObjectStoreError> {
    if !response.status().is_success() {
        return Err(status(&response));
    }
    response.text().await.map_err(transport)
}

/// The address's hex digits, which follow its algorithm prefix.
fn hex(address: Address) -> String {
    let text = address.to_string();
    text.strip_prefix("sha256:").unwrap_or(&text).to_owned()
}

/// The address of the object at `key`, which a listing of `prefix` returned; `None` where the key
/// holds anything but 64 lowercase hex digits after the prefix, which no object of this store's
/// is written under.
fn listed_address(prefix: &str, key: &str) -> Option<Address> {
    let digits = key.strip_prefix(prefix)?;
    if digits.contains('/') {
        return None;
    }
    format!("sha256:{digits}").parse().ok()
}

/// The seconds since 1970-01-01T00:00:00Z of `text`, a time as S3 lists one:
/// `YYYY-MM-DDTHH:MM:SS`, any fraction of a second, then `Z`.
fn listed_time(text: &str) -> Option<i64> {
    let number = |range: std::ops::Range<usize>| -> Option<i64> {
        let digits = text.get(range)?;
        if digits.bytes().all(|byte| byte.is_ascii_digit()) {
            digits.parse().ok()
        } else {
            None
        }
    };
    let separators = [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')];
    if !separators
        .iter()
        .all(|(at, expected)| text.as_bytes().get(*at) == Some(expected))
        || !text.ends_with('Z')
    {
        return None;
    }
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
        return None;
    }
    // Days from the civil date, after Howard Hinnant's `days_from_civil`.
    let shifted = if month <= 2 { year - 1 } else { year };
    let era = shifted.div_euclid(400);
    let year_of_era = shifted - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// The base64 of the address's digest, the form `x-amz-checksum-sha256` takes.
fn checksum(address: Address) -> String {
    STANDARD.encode(address.digest())
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

impl S3ObjectStore {
    /// A store over `bucket` at `endpoint`, refusing uploads above `max_upload_size` bytes, whose
    /// requests to the store are bounded by `timeouts`.
    ///
    /// # Errors
    ///
    /// [`ObjectStoreError::Backend`] where `endpoint` is not an `http` or `https` URL,
    /// `max_upload_size` exceeds [`SINGLE_PUT_LIMIT`] or the HTTP client cannot be built.
    pub fn new(
        endpoint: &str,
        region: &str,
        bucket: &str,
        access_key: &str,
        secret_key: &str,
        max_upload_size: u64,
        timeouts: Timeouts,
    ) -> Result<Self, ObjectStoreError> {
        if max_upload_size > SINGLE_PUT_LIMIT {
            return Err(backend(format!(
                "maximum upload size {max_upload_size} exceeds the single PUT limit {SINGLE_PUT_LIMIT}"
            )));
        }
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
            public: None,
            credentials: Credentials::new(access_key, secret_key),
            client,
            expiry: DEFAULT_EXPIRY,
            max_upload_size,
        })
    }

    /// This store with the grants it gives clients of the user API signed for `endpoint`, the
    /// address at which they reach the store, and every other request at the address it was made
    /// with (issue #495). The bucket, region, keys and path style are the same at both addresses.
    ///
    /// # Errors
    ///
    /// [`ObjectStoreError::Backend`] where `endpoint` is not an `https` URL, or an `http` one of
    /// a loopback host, which only a test uses.
    pub fn with_public_endpoint(mut self, endpoint: &str) -> Result<Self, ObjectStoreError> {
        let url: reqwest::Url = endpoint.parse().map_err(backend)?;
        let loopback = url.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        });
        if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
            return Err(backend(format!(
                "the public endpoint {url} is not https; only a loopback host may be http"
            )));
        }
        self.public = Some(Outside {
            bucket: Bucket::new(
                url,
                UrlStyle::Path,
                self.bucket.name().to_owned(),
                self.bucket.region().to_owned(),
            )
            .map_err(backend)?,
            credentials: None,
        });
        Ok(self)
    }

    /// This store with the grants it gives clients of the user API signed with `access_key` and
    /// `secret_key` instead of the store's own keys (issue #606), so that what leaves the server's
    /// network carries a signature only of keys that may read `objects/` and write `incoming/`.
    /// The job API's grants and every other request keep the store's own keys.
    ///
    /// # Errors
    ///
    /// [`ObjectStoreError::Backend`] where the store has no public endpoint
    /// ([`Self::with_public_endpoint`]), since only grants signed for it take these keys.
    pub fn with_public_credentials(
        mut self,
        access_key: &str,
        secret_key: &str,
    ) -> Result<Self, ObjectStoreError> {
        let Some(public) = self.public.as_mut() else {
            return Err(backend(
                "the public keys sign only grants for the public endpoint, and there is none",
            ));
        };
        public.credentials = Some(Credentials::new(access_key, secret_key));
        Ok(self)
    }

    /// The bucket a grant for `holder` is signed for, and the keys it is signed with.
    fn signing(&self, holder: Holder) -> (&Bucket, &Credentials) {
        match (holder, &self.public) {
            (Holder::Client, Some(public)) => (
                &public.bucket,
                public.credentials.as_ref().unwrap_or(&self.credentials),
            ),
            (Holder::Client, None) | (Holder::Job, _) => (&self.bucket, &self.credentials),
        }
    }

    /// The store's own bucket and keys, which its own requests are signed for.
    const fn own(&self) -> (&Bucket, &Credentials) {
        (&self.bucket, &self.credentials)
    }

    /// A grant to upload, to `key`, `size` bytes whose SHA-256 is `address`'s, signed for the
    /// bucket with the keys given.
    fn upload(
        &self,
        (bucket, credentials): (&Bucket, &Credentials),
        key: &str,
        address: Address,
        size: u64,
    ) -> Result<Grant, ObjectStoreError> {
        if size > self.max_upload_size {
            return Err(backend(format!(
                "object of {size} bytes exceeds the maximum upload size {}",
                self.max_upload_size
            )));
        }
        let issued_at = now();
        let checksum = checksum(address);
        let mut action = bucket.put_object(Some(credentials), key);
        action
            .headers_mut()
            .insert("content-length", size.to_string());
        action
            .headers_mut()
            .insert("x-amz-checksum-sha256", checksum.clone());
        let url = action.sign(self.expiry);
        Ok(self.grant(
            GrantMethod::Put,
            url,
            vec![
                ("content-length".to_owned(), size.to_string()),
                ("x-amz-checksum-sha256".to_owned(), checksum),
            ],
            issued_at,
        ))
    }

    /// A grant to download the bytes stored under `key`, signed for the bucket with the keys
    /// given.
    fn download(&self, (bucket, credentials): (&Bucket, &Credentials), key: &str) -> Grant {
        let issued_at = now();
        let url = bucket.get_object(Some(credentials), key).sign(self.expiry);
        self.grant(GrantMethod::Get, url, Vec::new(), issued_at)
    }

    /// This store with grants that last `expiry`.
    #[must_use]
    pub const fn with_expiry(mut self, expiry: Duration) -> Self {
        self.expiry = expiry;
        self
    }

    fn key(repository: RepositoryId, address: Address) -> String {
        format!("{}{}", Self::prefix(repository), hex(address))
    }

    /// What every key of the repository's objects starts with, and no other key does.
    fn prefix(repository: RepositoryId) -> String {
        format!("{OBJECTS}/{repository}/")
    }

    fn incoming_key(repository: RepositoryId, upload: UploadId) -> String {
        format!("{}{upload}", Self::incoming_prefix(repository))
    }

    /// What every key of the repository's uploads starts with, and no other key does.
    fn incoming_prefix(repository: RepositoryId) -> String {
        format!("{INCOMING}/{repository}/")
    }

    /// Removes the objects at `keys`, at most 1,000 of them; a key that holds nothing is passed
    /// over.
    async fn remove_keys(&self, keys: &[String]) -> Result<(), ObjectStoreError> {
        let objects: Vec<ObjectIdentifier> = keys
            .iter()
            .map(|key| ObjectIdentifier::new(key.clone()))
            .collect();
        let mut delete = self
            .bucket
            .delete_objects(Some(&self.credentials), objects.iter());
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
        let removed = DeleteObjectsResponse::parse(&body(removed).await?).map_err(backend)?;
        match removed.errors.first() {
            Some(error) => Err(backend(format!(
                "the store did not remove {}: {}",
                error.key, error.code
            ))),
            None => Ok(()),
        }
    }

    /// Removes up to 1,000 of the objects whose keys start with `prefix`, and returns how many.
    async fn remove_listed(&self, prefix: String) -> Result<u64, ObjectStoreError> {
        let mut list = self.bucket.list_objects_v2(Some(&self.credentials));
        list.with_prefix(prefix);
        list.query_mut().insert("max-keys", REMOVAL_BATCH);
        let url = list.sign(self.expiry);
        let listed = self.client.get(url).send().await.map_err(transport)?;
        let listed = ListObjectsV2::parse_response(&body(listed).await?).map_err(backend)?;
        let keys: Vec<String> = listed
            .contents
            .into_iter()
            .map(|object| object.key)
            .collect();
        if keys.is_empty() {
            return Ok(0);
        }
        self.remove_keys(&keys).await?;
        u64::try_from(keys.len()).map_err(backend)
    }

    fn grant(
        &self,
        method: GrantMethod,
        url: impl Display,
        headers: Vec<(String, String)>,
        issued_at: i64,
    ) -> Grant {
        let lifetime = i64::try_from(self.expiry.as_secs()).unwrap_or(i64::MAX);
        Grant {
            url: url.to_string(),
            method,
            headers,
            expires_at: issued_at.saturating_add(lifetime),
        }
    }

    /// A `HEAD` request for the object, which carries its size and no bytes.
    async fn head(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<Response, ObjectStoreError> {
        let key = Self::key(repository, address);
        let url = self
            .bucket
            .head_object(Some(&self.credentials), &key)
            .sign(self.expiry);
        self.client.head(url).send().await.map_err(transport)
    }

    async fn send(
        &self,
        grant: &Grant,
        body: Option<Vec<u8>>,
    ) -> Result<Response, ObjectStoreError> {
        let mut request = match grant.method {
            GrantMethod::Get => self.client.get(&grant.url),
            GrantMethod::Put => self.client.put(&grant.url),
        };
        for (name, value) in &grant.headers {
            request = request.header(name, value);
        }
        if let Some(body) = body {
            request = request.body(body);
        }
        request.send().await.map_err(transport)
    }
}

#[async_trait::async_trait]
impl ObjectStore for S3ObjectStore {
    async fn put(
        &self,
        repository: RepositoryId,
        bytes: Vec<u8>,
    ) -> Result<Address, ObjectStoreError> {
        let address = Address::of(&bytes);
        let size = u64::try_from(bytes.len()).map_err(backend)?;
        let grant = self.upload(self.own(), &Self::key(repository, address), address, size)?;
        let response = self.send(&grant, Some(bytes)).await?;
        if response.status().is_success() {
            Ok(address)
        } else {
            Err(status(&response))
        }
    }

    async fn get(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<Vec<u8>, ObjectStoreError> {
        let grant = self.download(self.own(), &Self::key(repository, address));
        let response = self.send(&grant, None).await?;
        match response.status() {
            StatusCode::NOT_FOUND => Err(ObjectStoreError::NotFound(address)),
            code if code.is_success() => Ok(response.bytes().await.map_err(transport)?.to_vec()),
            _ => Err(status(&response)),
        }
    }

    async fn size(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<u64, ObjectStoreError> {
        let response = self.head(repository, address).await?;
        match response.status() {
            StatusCode::NOT_FOUND => Err(ObjectStoreError::NotFound(address)),
            code if code.is_success() => response
                .headers()
                .get(CONTENT_LENGTH)
                .and_then(|length| length.to_str().ok())
                .and_then(|length| length.parse().ok())
                .ok_or_else(|| backend("the store answered without a content length")),
            _ => Err(status(&response)),
        }
    }

    async fn remove_batch(&self, repository: RepositoryId) -> Result<u64, ObjectStoreError> {
        self.remove_listed(Self::prefix(repository)).await
    }

    async fn written(
        &self,
        repository: RepositoryId,
        after: Option<Address>,
        limit: usize,
    ) -> Result<Vec<Written>, ObjectStoreError> {
        let prefix = Self::prefix(repository);
        let mut list = self.bucket.list_objects_v2(Some(&self.credentials));
        list.with_prefix(prefix.as_str());
        if let Some(after) = after {
            list.with_start_after(Self::key(repository, after));
        }
        list.with_max_keys(limit.min(1000));
        let url = list.sign(self.expiry);
        let listed = self.client.get(url).send().await.map_err(transport)?;
        let listed = ListObjectsV2::parse_response(&body(listed).await?).map_err(backend)?;
        let mut written = Vec::new();
        for object in listed.contents {
            // Only a key of this store's own form is listed; anything else is never deleted.
            let Some(address) = listed_address(&prefix, &object.key) else {
                continue;
            };
            let written_at = object
                .last_modified
                .as_deref()
                .and_then(listed_time)
                .ok_or_else(|| backend(format!("the store lists {} without a time", object.key)))?;
            written.push(Written {
                address,
                written_at,
            });
        }
        Ok(written)
    }

    async fn remove(
        &self,
        repository: RepositoryId,
        addresses: &[Address],
    ) -> Result<(), ObjectStoreError> {
        for batch in addresses.chunks(1000) {
            let keys: Vec<String> = batch
                .iter()
                .map(|address| Self::key(repository, *address))
                .collect();
            self.remove_keys(&keys).await?;
        }
        Ok(())
    }

    async fn exists(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<bool, ObjectStoreError> {
        let response = self.head(repository, address).await?;
        match response.status() {
            StatusCode::NOT_FOUND => Ok(false),
            code if code.is_success() => Ok(true),
            _ => Err(status(&response)),
        }
    }

    async fn download_grant(
        &self,
        repository: RepositoryId,
        address: Address,
        holder: Holder,
    ) -> Result<Grant, ObjectStoreError> {
        Ok(self.download(self.signing(holder), &Self::key(repository, address)))
    }
}

fn incoming_failed(error: ObjectStoreError) -> IncomingUploadsError {
    IncomingUploadsError(error.to_string())
}

#[async_trait::async_trait]
impl IncomingUploads for S3ObjectStore {
    /// Signs the size and the checksum into the URL, as for an object at its own key.
    async fn grant(
        &self,
        repository: RepositoryId,
        upload: UploadId,
        address: Address,
        size: u64,
        holder: Holder,
    ) -> Result<Grant, IncomingUploadsError> {
        self.upload(
            self.signing(holder),
            &Self::incoming_key(repository, upload),
            address,
            size,
        )
        .map_err(incoming_failed)
    }

    async fn read(
        &self,
        repository: RepositoryId,
        upload: UploadId,
    ) -> Result<Option<Vec<u8>>, IncomingUploadsError> {
        let grant = self.download(self.own(), &Self::incoming_key(repository, upload));
        let response = self.send(&grant, None).await.map_err(incoming_failed)?;
        match response.status() {
            StatusCode::NOT_FOUND => Ok(None),
            code if code.is_success() => Ok(Some(
                response
                    .bytes()
                    .await
                    .map_err(|error| incoming_failed(transport(error)))?
                    .to_vec(),
            )),
            _ => Err(incoming_failed(status(&response))),
        }
    }

    async fn remove(
        &self,
        repository: RepositoryId,
        uploads: &[UploadId],
    ) -> Result<(), IncomingUploadsError> {
        for batch in uploads.chunks(1000) {
            let keys: Vec<String> = batch
                .iter()
                .map(|upload| Self::incoming_key(repository, *upload))
                .collect();
            self.remove_keys(&keys).await.map_err(incoming_failed)?;
        }
        Ok(())
    }

    async fn remove_batch(&self, repository: RepositoryId) -> Result<u64, IncomingUploadsError> {
        self.remove_listed(Self::incoming_prefix(repository))
            .await
            .map_err(incoming_failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_at(endpoint: &str) -> S3ObjectStore {
        S3ObjectStore::new(
            endpoint,
            "eu-test-1",
            "codehub",
            "access",
            "secret",
            1024,
            Timeouts {
                connect: Duration::from_secs(1),
                read: Duration::from_secs(1),
            },
        )
        .unwrap()
    }

    /// The host of a grant's URL.
    fn host(grant: &Grant) -> String {
        let url: reqwest::Url = grant.url.parse().unwrap();
        url.host_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn signs_a_clients_grants_for_the_public_endpoint_and_a_jobs_for_the_endpoint() {
        let store = store_at("http://objects.svc:9000")
            .with_public_endpoint("https://objects.example.org")
            .unwrap();
        let (repository, address) = (RepositoryId::new(7), Address::of(b"x"));
        for holder in [Holder::Client, Holder::Job] {
            let upload = IncomingUploads::grant(
                &store,
                repository,
                UploadId::from_bytes([1; 16]),
                address,
                1,
                holder,
            )
            .await
            .unwrap();
            let download = store
                .download_grant(repository, address, holder)
                .await
                .unwrap();
            let expected = match holder {
                Holder::Client => "objects.example.org",
                Holder::Job => "objects.svc",
            };
            assert_eq!(host(&upload), expected, "{holder:?}");
            assert_eq!(host(&download), expected, "{holder:?}");
            assert!(upload.url.contains("X-Amz-Signature="), "{}", upload.url);
        }

        // The control: without a public endpoint, a client's grant is the endpoint's.
        let store = store_at("http://objects.svc:9000");
        let grant = store
            .download_grant(repository, address, Holder::Client)
            .await
            .unwrap();
        assert_eq!(host(&grant), "objects.svc");
    }

    /// The access key a grant's URL names in its `X-Amz-Credential`, which is the key it was
    /// signed with.
    fn signed_by(grant: &Grant) -> String {
        let url: reqwest::Url = grant.url.parse().unwrap();
        let (_, credential) = url
            .query_pairs()
            .find(|(name, _)| name == "X-Amz-Credential")
            .unwrap();
        credential.split('/').next().unwrap().to_owned()
    }

    /// The upload and the download grant `store` gives `holder`.
    async fn grants(store: &S3ObjectStore, holder: Holder) -> [Grant; 2] {
        let (repository, address) = (RepositoryId::new(7), Address::of(b"x"));
        let upload = IncomingUploads::grant(
            store,
            repository,
            UploadId::from_bytes([1; 16]),
            address,
            1,
            holder,
        )
        .await
        .unwrap();
        let download = store
            .download_grant(repository, address, holder)
            .await
            .unwrap();
        [upload, download]
    }

    #[tokio::test]
    async fn signs_a_clients_grants_with_the_public_keys_and_a_jobs_with_the_stores_own() {
        let store = store_at("http://objects.svc:9000")
            .with_public_endpoint("https://objects.example.org")
            .unwrap()
            .with_public_credentials("outside", "outside-secret")
            .unwrap();
        for grant in grants(&store, Holder::Client).await {
            assert_eq!(signed_by(&grant), "outside", "{}", grant.url);
            assert_eq!(host(&grant), "objects.example.org");
        }
        for grant in grants(&store, Holder::Job).await {
            assert_eq!(signed_by(&grant), "access", "{}", grant.url);
            assert_eq!(host(&grant), "objects.svc");
        }

        // The control: without the public keys, a client's grants take the store's own.
        let store = store_at("http://objects.svc:9000")
            .with_public_endpoint("https://objects.example.org")
            .unwrap();
        for grant in grants(&store, Holder::Client).await {
            assert_eq!(signed_by(&grant), "access", "{}", grant.url);
            assert_eq!(host(&grant), "objects.example.org");
        }
    }

    #[test]
    fn refuses_public_keys_without_a_public_endpoint() {
        let refusal = store_at("http://objects.svc:9000")
            .with_public_credentials("outside", "outside-secret")
            .err()
            .map(|error| error.to_string());
        assert_eq!(
            refusal.as_deref(),
            Some(
                "object store failed: the public keys sign only grants for the public endpoint, \
                 and there is none"
            )
        );
        // The control: the same keys are taken once the store has a public endpoint.
        assert!(
            store_at("http://objects.svc:9000")
                .with_public_endpoint("https://objects.example.org")
                .unwrap()
                .with_public_credentials("outside", "outside-secret")
                .is_ok()
        );
    }

    #[test]
    fn takes_a_public_endpoint_over_https_or_a_loopback_one_over_http_only() {
        for endpoint in [
            "https://objects.example.org",
            "http://localhost:9000",
            "http://127.0.0.1:9000",
            "http://[::1]:9000",
        ] {
            assert!(
                store_at("http://objects.svc:9000")
                    .with_public_endpoint(endpoint)
                    .is_ok(),
                "{endpoint}"
            );
        }
        for endpoint in [
            "http://objects.example.org",
            "http://10.0.0.1:9000",
            "ftp://objects.example.org",
            "objects.example.org",
        ] {
            assert!(
                store_at("http://objects.svc:9000")
                    .with_public_endpoint(endpoint)
                    .is_err(),
                "{endpoint}"
            );
        }
    }

    #[test]
    fn encodes_the_digest_as_base64() {
        assert_eq!(
            checksum(Address::of(b"hello world")),
            "uU0nuZNNPgilLlLX2n2r+sSE7+N6U4DukIj3rOLvzek="
        );
    }

    #[test]
    fn keys_an_object_under_the_objects_namespace_its_repository_and_hex_digest() {
        assert_eq!(
            S3ObjectStore::key(RepositoryId::new(7), Address::of(b"hello world")),
            "objects/7/b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        );
    }

    #[test]
    fn lists_only_the_keys_of_the_repositorys_objects() {
        let prefix = S3ObjectStore::prefix(RepositoryId::new(7));
        let address = Address::of(b"hello world");
        let key = S3ObjectStore::key(RepositoryId::new(7), address);
        assert_eq!(listed_address(&prefix, &key), Some(address));
        assert_eq!(listed_address(&prefix, "objects/7/notes.txt"), None);
        assert_eq!(listed_address(&prefix, &format!("{key}/x")), None);
        assert_eq!(listed_address(&prefix, "oci/7/blobs/sha256/ab"), None);
        assert_eq!(
            listed_address(&prefix, &format!("objects/70/{}", hex(address))),
            None
        );
    }

    #[test]
    fn reads_a_listed_time_as_seconds() {
        assert_eq!(listed_time("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(listed_time("2026-12-22T10:20:29.000Z"), Some(1_797_934_829));
        assert_eq!(listed_time("2024-02-29T23:59:59Z"), Some(1_709_251_199));
        assert_eq!(listed_time("2026-12-22 10:20:29Z"), None);
        assert_eq!(listed_time("2026-13-22T10:20:29Z"), None);
    }

    #[test]
    fn refuses_a_maximum_above_the_single_put_limit() {
        let refused = S3ObjectStore::new(
            "http://127.0.0.1:1",
            "us-east-1",
            "b",
            "k",
            "s",
            SINGLE_PUT_LIMIT + 1,
            Timeouts {
                connect: Duration::from_secs(1),
                read: Duration::from_secs(1),
            },
        );
        assert!(refused.is_err());
    }
}
