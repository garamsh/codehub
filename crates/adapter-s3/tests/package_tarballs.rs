//! The npm registries' tarballs in S3 against the RustFS the checks run (`dev/test.env`). Every
//! test uses repository ids no other test uses, and removes only what it stored.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use adapter_s3::{S3PackageTarballs, Timeouts};
use app::domain::organisation::repository::RepositoryId;
use app::domain::registry::package::TarballDigest;
use app::port::driven::registry::package_tarballs::{PackageTarballs, PackageTarballsError};
use reqwest::StatusCode;

#[cfg(test)]
fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set; run through `make test`"))
}

#[cfg(test)]
fn tarballs() -> S3PackageTarballs {
    S3PackageTarballs::new(
        &env("CODEHUB_TEST_S3_ENDPOINT"),
        &env("CODEHUB_TEST_S3_REGION"),
        &env("CODEHUB_TEST_S3_BUCKET"),
        &env("CODEHUB_TEST_S3_ACCESS_KEY"),
        &env("CODEHUB_TEST_S3_SECRET_KEY"),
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

/// The status of `method` on the raw key `key` of the bucket.
#[cfg(test)]
async fn raw(method: reqwest::Method, key: &str) -> StatusCode {
    use rusty_s3::S3Action;
    let bucket = rusty_s3::Bucket::new(
        env("CODEHUB_TEST_S3_ENDPOINT").parse().unwrap(),
        rusty_s3::UrlStyle::Path,
        env("CODEHUB_TEST_S3_BUCKET"),
        env("CODEHUB_TEST_S3_REGION"),
    )
    .unwrap();
    let credentials = rusty_s3::Credentials::new(
        env("CODEHUB_TEST_S3_ACCESS_KEY"),
        env("CODEHUB_TEST_S3_SECRET_KEY"),
    );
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
async fn a_tarball_is_read_back_by_its_repository_and_digest() {
    let store = tarballs();
    let repository = fresh_repository();
    let other = fresh_repository();
    let digest = TarballDigest::of(b"tarball");

    store
        .put(repository, &digest, b"tarball".to_vec())
        .await
        .unwrap();
    let read = store.get(repository, &digest).await;
    // The same digest under another repository is not there.
    let elsewhere = store.get(other, &digest).await;
    let missing = store.get(repository, &TarballDigest::of(b"other")).await;
    store.remove_batch(repository).await.unwrap();

    assert_eq!(read.unwrap(), b"tarball");
    assert!(matches!(elsewhere, Err(PackageTarballsError::NotFound)));
    assert!(matches!(missing, Err(PackageTarballsError::NotFound)));
}

#[tokio::test]
async fn a_removal_takes_the_repositorys_tarballs_and_leaves_the_other_namespaces() {
    let store = tarballs();
    let removed = fresh_repository();
    for content in [b"one".as_slice(), b"two"] {
        store
            .put(removed, &TarballDigest::of(content), content.to_vec())
            .await
            .unwrap();
    }
    // The same id in each other namespace of the bucket, and an id this one is a prefix of.
    let kept = [
        format!("objects/{removed}/object"),
        format!("oci/{removed}/blob"),
        format!("bundles/{removed}/index.json"),
        format!("npm/{removed}0/package.tgz"),
    ];
    for key in &kept {
        assert_eq!(raw(reqwest::Method::PUT, key).await, StatusCode::OK);
    }

    let first = store.remove_batch(removed).await.unwrap();
    let second = store.remove_batch(removed).await.unwrap();
    let gone = store.get(removed, &TarballDigest::of(b"one")).await;
    let mut left = Vec::new();
    for key in &kept {
        left.push(raw(reqwest::Method::HEAD, key).await);
        raw(reqwest::Method::DELETE, key).await;
    }

    assert_eq!((first, second), (2, 0));
    assert!(matches!(gone, Err(PackageTarballsError::NotFound)));
    assert_eq!(left, [StatusCode::OK; 4]);
}
