//! The S3 object store against the RustFS the checks run (`dev/test.env`). Every test uses
//! repository ids no other test uses, and removes only what it stored.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use adapter_s3::{S3ObjectStore, Timeouts};
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::upload::UploadId;
use app::port::driven::store::incoming_uploads::IncomingUploads;
use app::port::driven::store::object_store::{
    Grant, GrantMethod, Holder, ObjectStore, ObjectStoreError,
};
use reqwest::StatusCode;

const MAX_UPLOAD_SIZE: u64 = 1024;

#[cfg(test)]
fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set; run through `make test`"))
}

#[cfg(test)]
fn store(max_upload_size: u64) -> S3ObjectStore {
    S3ObjectStore::new(
        &env("CODEHUB_TEST_S3_ENDPOINT"),
        &env("CODEHUB_TEST_S3_REGION"),
        &env("CODEHUB_TEST_S3_BUCKET"),
        &env("CODEHUB_TEST_S3_ACCESS_KEY"),
        &env("CODEHUB_TEST_S3_SECRET_KEY"),
        max_upload_size,
        Timeouts {
            connect: Duration::from_secs(5),
            read: Duration::from_secs(10),
        },
    )
    .unwrap()
}

/// A repository id drawn from a per-process random key, so parallel tests and other crates'
/// tests sharing the bucket do not meet.
#[cfg(test)]
fn fresh_repository() -> RepositoryId {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let clock = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    RepositoryId::new(RandomState::new().hash_one((COUNTER.fetch_add(1, Ordering::Relaxed), clock)))
}

/// Sends `bytes` the way a client holding `grant` does.
#[cfg(test)]
async fn upload(grant: &Grant, bytes: &[u8]) -> StatusCode {
    upload_without(grant, bytes, "").await
}

/// Sends `bytes` with every header of `grant` but `omitted`, which the HTTP client then sets
/// from the body.
#[cfg(test)]
async fn upload_without(grant: &Grant, bytes: &[u8], omitted: &str) -> StatusCode {
    assert_eq!(grant.method, GrantMethod::Put);
    let mut request = reqwest::Client::new().put(&grant.url).body(bytes.to_vec());
    for (name, value) in grant.headers.iter().filter(|(name, _)| name != omitted) {
        request = request.header(name, value);
    }
    request.send().await.unwrap().status()
}

#[cfg(test)]
async fn download(grant: &Grant) -> (StatusCode, Vec<u8>) {
    assert_eq!(grant.method, GrantMethod::Get);
    let response = reqwest::Client::new().get(&grant.url).send().await.unwrap();
    let status = response.status();
    (status, response.bytes().await.unwrap().to_vec())
}

#[tokio::test]
async fn rejects_an_upload_of_another_size_than_the_grant() {
    let store = store(MAX_UPLOAD_SIZE);
    let repository = fresh_repository();
    let bytes = b"a body of the size granted";
    let address = Address::of(bytes);
    let grant = |size| {
        IncomingUploads::grant(
            &store,
            repository,
            fresh_upload(),
            address,
            size,
            Holder::Client,
        )
    };
    let too_short = grant(bytes.len() as u64 - 1).await.unwrap();

    let refused = upload_without(&too_short, bytes, "content-length").await;
    assert_eq!(refused, StatusCode::FORBIDDEN);

    let exact = grant(bytes.len() as u64).await.unwrap();
    assert!(upload(&exact, bytes).await.is_success());
}

#[tokio::test]
async fn refuses_a_grant_above_the_maximum_size() {
    let store = store(MAX_UPLOAD_SIZE);
    let repository = fresh_repository();
    let address = Address::of(b"any");
    let grant = |size| {
        IncomingUploads::grant(
            &store,
            repository,
            fresh_upload(),
            address,
            size,
            Holder::Client,
        )
    };

    assert!(grant(MAX_UPLOAD_SIZE + 1).await.is_err());
    assert!(grant(MAX_UPLOAD_SIZE).await.is_ok());
}

#[tokio::test]
async fn keeps_one_address_apart_in_two_repositories() {
    let store = store(MAX_UPLOAD_SIZE);
    let (first, second) = (fresh_repository(), fresh_repository());
    let bytes = b"the same bytes in two repositories";

    let address = store.put(first, bytes.to_vec()).await.unwrap();

    assert!(store.exists(first, address).await.unwrap());
    assert!(!store.exists(second, address).await.unwrap());
    assert_eq!(
        store.get(second, address).await,
        Err(ObjectStoreError::NotFound(address))
    );

    assert_eq!(store.put(second, bytes.to_vec()).await.unwrap(), address);
    assert_eq!(store.get(first, address).await.unwrap(), bytes);
    assert_eq!(store.get(second, address).await.unwrap(), bytes);
}

#[tokio::test]
async fn serves_a_download_grant() {
    let store = store(MAX_UPLOAD_SIZE);
    let (repository, other) = (fresh_repository(), fresh_repository());
    let bytes = b"downloaded through a grant";
    let address = store.put(repository, bytes.to_vec()).await.unwrap();

    let grant = store
        .download_grant(repository, address, Holder::Client)
        .await
        .unwrap();
    assert_eq!(download(&grant).await, (StatusCode::OK, bytes.to_vec()));

    let elsewhere = store
        .download_grant(other, address, Holder::Client)
        .await
        .unwrap();
    assert_eq!(download(&elsewhere).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn reports_a_missing_object_as_not_found() {
    let store = store(MAX_UPLOAD_SIZE);
    let address = Address::of(b"never stored");

    assert_eq!(
        store.get(fresh_repository(), address).await,
        Err(ObjectStoreError::NotFound(address))
    );
}

#[tokio::test]
async fn stops_a_grant_working_when_its_expiry_passes() {
    let repository = fresh_repository();
    // `put` signs its own request with the store's expiry, whose window of a second or less a
    // request can miss, so the object goes in through a store of the default expiry.
    let address = store(MAX_UPLOAD_SIZE)
        .put(repository, b"expiring".to_vec())
        .await
        .unwrap();
    let store = store(MAX_UPLOAD_SIZE).with_expiry(Duration::from_secs(1));
    let grant = store
        .download_grant(repository, address, Holder::Client)
        .await
        .unwrap();

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert!((grant.expires_at - now).abs() <= 2);

    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(download(&grant).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn gives_a_grant_the_default_expiry_of_fifteen_minutes() {
    let store = store(MAX_UPLOAD_SIZE);
    let repository = fresh_repository();
    let grant = store
        .download_grant(repository, Address::of(b"x"), Holder::Client)
        .await
        .unwrap();

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert!((grant.expires_at - now - 900).abs() <= 2);
    assert!(grant.url.contains("X-Amz-Expires=900"));
}

#[tokio::test]
async fn answers_the_size_of_a_stored_blob_and_not_found_for_a_missing_one() {
    test_support::contract::object_store::answers_the_size_of_a_stored_blob_and_not_found_for_a_missing_one(
        &store(MAX_UPLOAD_SIZE),
        fresh_repository(),
        fresh_repository(),
    )
    .await;
}

/// The timeouts the tests below use: short, so that a hang shows at once.
#[cfg(test)]
const SHORT: Timeouts = Timeouts {
    connect: Duration::from_secs(5),
    read: Duration::from_millis(300),
};

/// A store at `endpoint`, with the short timeouts.
#[cfg(test)]
fn store_at(endpoint: &str) -> S3ObjectStore {
    S3ObjectStore::new(endpoint, "us-east-1", "b", "k", "s", MAX_UPLOAD_SIZE, SHORT).unwrap()
}

/// A store at a listener that takes connections into its backlog and never reads or answers one;
/// the listener is returned to keep it open.
#[cfg(test)]
fn hung_store() -> (S3ObjectStore, std::net::TcpListener) {
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let store = store_at(&format!("http://{}", silent.local_addr().unwrap()));
    (store, silent)
}

/// A store at the real RustFS with the same short timeouts.
#[cfg(test)]
fn short_store() -> S3ObjectStore {
    S3ObjectStore::new(
        &env("CODEHUB_TEST_S3_ENDPOINT"),
        &env("CODEHUB_TEST_S3_REGION"),
        &env("CODEHUB_TEST_S3_BUCKET"),
        &env("CODEHUB_TEST_S3_ACCESS_KEY"),
        &env("CODEHUB_TEST_S3_SECRET_KEY"),
        MAX_UPLOAD_SIZE,
        SHORT,
    )
    .unwrap()
}

#[tokio::test]
async fn fails_a_request_the_store_never_answers_within_the_timeout() {
    let (hung, _silent) = hung_store();
    let repository = fresh_repository();
    let blob = Address::of(b"never stored");

    let started = std::time::Instant::now();
    let outcome = tokio::time::timeout(Duration::from_secs(10), hung.size(repository, blob))
        .await
        .expect("the request was not bounded");

    assert!(
        matches!(outcome, Err(ObjectStoreError::Backend(_))),
        "{outcome:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    // The control: the same timeouts against the real store get an answer, not a timeout.
    assert!(matches!(
        short_store().size(repository, blob).await,
        Err(ObjectStoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn fails_a_transfer_that_goes_idle_for_longer_than_the_timeout() {
    let (hung, _silent) = hung_store();
    let repository = fresh_repository();
    let blob = Address::of(b"never stored");

    let outcome = tokio::time::timeout(Duration::from_secs(10), hung.get(repository, blob))
        .await
        .expect("the transfer was not bounded");

    assert!(
        matches!(outcome, Err(ObjectStoreError::Backend(_))),
        "{outcome:?}"
    );
    // The control: the same timeouts against the real store get an answer, not a timeout.
    assert!(matches!(
        short_store().get(repository, blob).await,
        Err(ObjectStoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn removes_a_repositorys_objects_and_no_other() {
    let store = store(MAX_UPLOAD_SIZE);
    let (removed, kept) = (fresh_repository(), fresh_repository());
    let bytes = b"stored in two repositories";
    let address = Address::of(bytes);
    for repository in [removed, kept] {
        assert_eq!(
            store.put(repository, bytes.to_vec()).await.unwrap(),
            address
        );
    }

    assert_eq!(ObjectStore::remove_batch(&store, removed).await.unwrap(), 1);
    assert_eq!(ObjectStore::remove_batch(&store, removed).await.unwrap(), 0);

    assert!(!store.exists(removed, address).await.unwrap());
    assert!(store.exists(kept, address).await.unwrap());
}

/// An upload id drawn as [`fresh_repository`] draws a repository's.
#[cfg(test)]
fn fresh_upload() -> UploadId {
    let half = || fresh_repository().value().to_be_bytes();
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&half());
    bytes[8..].copy_from_slice(&half());
    UploadId::from_bytes(bytes)
}

#[tokio::test]
async fn takes_an_upload_at_its_own_key_checked_as_its_grant_says_and_not_at_the_contents() {
    let store = store(MAX_UPLOAD_SIZE);
    let repository = fresh_repository();
    let upload = fresh_upload();
    let bytes = b"uploaded to its own key";
    let address = Address::of(bytes);
    let grant = IncomingUploads::grant(
        &store,
        repository,
        upload,
        address,
        bytes.len() as u64,
        Holder::Client,
    )
    .await
    .unwrap();
    assert_eq!(store.read(repository, upload).await.unwrap(), None);

    let wrong = bytes.to_ascii_uppercase();
    assert_eq!(self::upload(&grant, &wrong).await, StatusCode::BAD_REQUEST);
    assert_eq!(store.read(repository, upload).await.unwrap(), None);
    assert!(self::upload(&grant, bytes).await.is_success());

    assert_eq!(
        store.read(repository, upload).await.unwrap(),
        Some(bytes.to_vec())
    );
    assert!(!store.exists(repository, address).await.unwrap());
    IncomingUploads::remove(&store, repository, &[upload])
        .await
        .unwrap();
    assert_eq!(store.read(repository, upload).await.unwrap(), None);
}

#[tokio::test]
async fn removes_a_repositorys_uploads_apart_from_its_objects_and_no_others() {
    let store = store(MAX_UPLOAD_SIZE);
    let (removed, kept) = (fresh_repository(), fresh_repository());
    let upload = fresh_upload();
    let bytes = b"an upload not yet accepted";
    for repository in [removed, kept] {
        let grant = IncomingUploads::grant(
            &store,
            repository,
            upload,
            Address::of(bytes),
            bytes.len() as u64,
            Holder::Job,
        )
        .await
        .unwrap();
        assert_eq!(self::upload(&grant, bytes).await, StatusCode::OK);
    }
    let object = store.put(removed, b"an object".to_vec()).await.unwrap();

    assert_eq!(ObjectStore::remove_batch(&store, removed).await.unwrap(), 1);
    assert!(store.read(removed, upload).await.unwrap().is_some());
    assert_eq!(
        IncomingUploads::remove_batch(&store, removed)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        IncomingUploads::remove_batch(&store, removed)
            .await
            .unwrap(),
        0
    );

    assert_eq!(store.read(removed, upload).await.unwrap(), None);
    assert!(!store.exists(removed, object).await.unwrap());
    assert!(store.read(kept, upload).await.unwrap().is_some());
    IncomingUploads::remove_batch(&store, kept).await.unwrap();
}

/// The status of `method` on the raw key `key` of the bucket, signed with the store's own keys.
#[cfg(test)]
async fn raw(method: reqwest::Method, key: &str) -> StatusCode {
    raw_signed(
        "CODEHUB_TEST_S3_ACCESS_KEY",
        "CODEHUB_TEST_S3_SECRET_KEY",
        method,
        key,
    )
    .await
}

/// The status of `method` on the raw key `key` of the bucket, signed with the keys the variables
/// `access_key` and `secret_key` hold.
#[cfg(test)]
async fn raw_signed(
    access_key: &str,
    secret_key: &str,
    method: reqwest::Method,
    key: &str,
) -> StatusCode {
    use rusty_s3::S3Action;
    let bucket = rusty_s3::Bucket::new(
        env("CODEHUB_TEST_S3_ENDPOINT").parse().unwrap(),
        rusty_s3::UrlStyle::Path,
        env("CODEHUB_TEST_S3_BUCKET"),
        env("CODEHUB_TEST_S3_REGION"),
    )
    .unwrap();
    let credentials = rusty_s3::Credentials::new(env(access_key), env(secret_key));
    let minute = Duration::from_secs(60);
    let url = match method {
        reqwest::Method::PUT => bucket.put_object(Some(&credentials), key).sign(minute),
        reqwest::Method::DELETE => bucket.delete_object(Some(&credentials), key).sign(minute),
        _ => bucket.head_object(Some(&credentials), key).sign(minute),
    };
    let answer = reqwest::Client::new().request(method, url).send().await;
    answer.unwrap().status()
}

#[tokio::test]
async fn a_removal_leaves_the_other_formats_and_the_ids_that_only_start_alike() {
    let store = store(MAX_UPLOAD_SIZE);
    let removed = fresh_repository();
    let stored = store.put(removed, b"an object".to_vec()).await.unwrap();
    // The same id in each other namespace of the bucket, where objects were before the
    // namespaces, and an id this one is a prefix of.
    let kept = [
        format!("oci/{removed}/blob"),
        format!("npm/{removed}/package"),
        format!("bundles/{removed}/index.json"),
        format!("{removed}/object"),
        format!("objects/{removed}0/object"),
    ];
    for key in &kept {
        assert_eq!(raw(reqwest::Method::PUT, key).await, StatusCode::OK);
    }

    let first = ObjectStore::remove_batch(&store, removed).await.unwrap();
    let second = ObjectStore::remove_batch(&store, removed).await.unwrap();
    let mut left = Vec::new();
    for key in &kept {
        left.push(raw(reqwest::Method::HEAD, key).await);
        raw(reqwest::Method::DELETE, key).await;
    }

    assert_eq!((first, second), (1, 0));
    assert!(!store.exists(removed, stored).await.unwrap());
    assert_eq!(left, [StatusCode::OK; 5]);
}

/// The test store's endpoint at another host that reaches the same store, `localhost` for
/// `127.0.0.1` and the other way round, as the public endpoint of a store whose clients reach it
/// by another name.
#[cfg(test)]
fn elsewhere(endpoint: &str) -> String {
    if endpoint.contains("://127.0.0.1") {
        endpoint.replacen("://127.0.0.1", "://localhost", 1)
    } else {
        endpoint.replacen("://localhost", "://127.0.0.1", 1)
    }
}

#[tokio::test]
async fn a_clients_grants_signed_for_the_public_endpoint_upload_and_download_there() {
    let endpoint = env("CODEHUB_TEST_S3_ENDPOINT");
    let public = elsewhere(&endpoint);
    assert_ne!(public, endpoint);
    let store = store(MAX_UPLOAD_SIZE)
        .with_public_endpoint(&public)
        .unwrap();
    let repository = fresh_repository();
    let bytes = b"uploaded at the public endpoint";
    let address = Address::of(bytes);

    let uploaded = fresh_upload();
    let grant = IncomingUploads::grant(
        &store,
        repository,
        uploaded,
        address,
        bytes.len() as u64,
        Holder::Client,
    )
    .await
    .unwrap();
    assert!(grant.url.starts_with(&public), "{}", grant.url);
    assert!(upload(&grant, bytes).await.is_success());
    assert_eq!(
        store.read(repository, uploaded).await.unwrap(),
        Some(bytes.to_vec())
    );
    IncomingUploads::remove(&store, repository, &[uploaded])
        .await
        .unwrap();
    assert_eq!(
        store.put(repository, bytes.to_vec()).await.unwrap(),
        address
    );

    let grant = store
        .download_grant(repository, address, Holder::Client)
        .await
        .unwrap();
    assert!(grant.url.starts_with(&public), "{}", grant.url);
    assert_eq!(download(&grant).await, (StatusCode::OK, bytes.to_vec()));

    // A job's grant, and the store's own reads, stay at the endpoint and find the same bytes.
    let grant = store
        .download_grant(repository, address, Holder::Job)
        .await
        .unwrap();
    assert!(grant.url.starts_with(&endpoint), "{}", grant.url);
    assert_eq!(download(&grant).await, (StatusCode::OK, bytes.to_vec()));
    assert_eq!(store.get(repository, address).await.unwrap(), bytes);
}

/// The access key a grant's URL names in its `X-Amz-Credential`, which is the key it was signed
/// with.
#[cfg(test)]
fn signed_by(grant: &Grant) -> String {
    let url: reqwest::Url = grant.url.parse().unwrap();
    let (_, credential) = url
        .query_pairs()
        .find(|(name, _)| name == "X-Amz-Credential")
        .unwrap();
    credential.split('/').next().unwrap().to_owned()
}

#[tokio::test]
async fn a_clients_grants_signed_with_keys_that_only_get_objects_and_put_uploads_work() {
    let public = elsewhere(&env("CODEHUB_TEST_S3_ENDPOINT"));
    let narrow = env("CODEHUB_TEST_S3_PUBLIC_ACCESS_KEY");
    let store = store(MAX_UPLOAD_SIZE)
        .with_public_endpoint(&public)
        .unwrap()
        .with_public_credentials(&narrow, &env("CODEHUB_TEST_S3_PUBLIC_SECRET_KEY"))
        .unwrap();
    let repository = fresh_repository();
    let bytes = b"uploaded with the public keys";
    let address = Address::of(bytes);

    // The setup: the public keys may not put an object's key, which the store's own keys may.
    let key = format!("objects/{repository}/{}", "0".repeat(64));
    assert_eq!(
        raw_signed(
            "CODEHUB_TEST_S3_PUBLIC_ACCESS_KEY",
            "CODEHUB_TEST_S3_PUBLIC_SECRET_KEY",
            reqwest::Method::PUT,
            &key,
        )
        .await,
        StatusCode::FORBIDDEN
    );
    assert!(raw(reqwest::Method::PUT, &key).await.is_success());
    assert!(raw(reqwest::Method::DELETE, &key).await.is_success());

    let uploaded = fresh_upload();
    let grant = IncomingUploads::grant(
        &store,
        repository,
        uploaded,
        address,
        bytes.len() as u64,
        Holder::Client,
    )
    .await
    .unwrap();
    assert_eq!(signed_by(&grant), narrow, "{}", grant.url);
    assert!(upload(&grant, bytes).await.is_success());
    assert_eq!(
        store.read(repository, uploaded).await.unwrap(),
        Some(bytes.to_vec())
    );
    IncomingUploads::remove(&store, repository, &[uploaded])
        .await
        .unwrap();
    assert_eq!(
        store.put(repository, bytes.to_vec()).await.unwrap(),
        address
    );

    let grant = store
        .download_grant(repository, address, Holder::Client)
        .await
        .unwrap();
    assert_eq!(signed_by(&grant), narrow, "{}", grant.url);
    assert_eq!(download(&grant).await, (StatusCode::OK, bytes.to_vec()));

    // A job's grant keeps the store's own keys.
    let grant = store
        .download_grant(repository, address, Holder::Job)
        .await
        .unwrap();
    assert_eq!(
        signed_by(&grant),
        env("CODEHUB_TEST_S3_ACCESS_KEY"),
        "{}",
        grant.url
    );
    assert_eq!(download(&grant).await, (StatusCode::OK, bytes.to_vec()));
    ObjectStore::remove_batch(&store, repository).await.unwrap();
}
