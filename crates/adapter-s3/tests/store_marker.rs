//! The installation's mark in the RustFS the checks run (`dev/test.env`). Each test writes the
//! mark at a key of its own under `installation/`, never at the deployment's, which the servers
//! of other tests sharing the bucket write.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use adapter_s3::{S3StoreMarker, Timeouts};
use app::port::driven::organisation::ownership::{Marked, Stamp, StoreMark, StoreMarker};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};

#[cfg(test)]
fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set; run through `make test`"))
}

/// A key of `installation/` no other test uses.
#[cfg(test)]
fn fresh_key() -> String {
    let clock = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let drawn = RandomState::new().hash_one(clock);
    format!("installation/test-{drawn:016x}.json")
}

#[cfg(test)]
fn marker(key: &str) -> S3StoreMarker {
    S3StoreMarker::new(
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
    .with_key(key)
}

/// Sends `method` for `key` of the test bucket, with `body`.
#[cfg(test)]
async fn send(method: reqwest::Method, key: &str, body: &[u8]) -> reqwest::StatusCode {
    let bucket = Bucket::new(
        env("CODEHUB_TEST_S3_ENDPOINT").parse().unwrap(),
        UrlStyle::Path,
        env("CODEHUB_TEST_S3_BUCKET"),
        env("CODEHUB_TEST_S3_REGION"),
    )
    .unwrap();
    let credentials = Credentials::new(
        env("CODEHUB_TEST_S3_ACCESS_KEY"),
        env("CODEHUB_TEST_S3_SECRET_KEY"),
    );
    let expiry = Duration::from_secs(60);
    let url = if method == reqwest::Method::PUT {
        bucket.put_object(Some(&credentials), key).sign(expiry)
    } else {
        bucket.delete_object(Some(&credentials), key).sign(expiry)
    };
    reqwest::Client::new()
        .request(method, url)
        .body(body.to_vec())
        .send()
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn writes_the_mark_once_and_replaces_only_the_version_read() {
    let key = fresh_key();
    let marker = marker(&key);
    let first = StoreMark {
        installation: "one".to_owned(),
        highest_repository: 3,
        stamp: Stamp(1),
    };
    let other = StoreMark {
        installation: "other".to_owned(),
        highest_repository: 9,
        stamp: Stamp(2),
    };

    assert_eq!(marker.read().await.unwrap(), Marked::Absent);
    assert!(marker.create(&first).await.unwrap());
    assert!(!marker.create(&other).await.unwrap());
    let Marked::Present(read, version) = marker.read().await.unwrap() else {
        panic!("not marked");
    };
    assert_eq!(read, first);

    let raised = StoreMark {
        highest_repository: 7,
        stamp: Stamp(u128::MAX - 1),
        ..first.clone()
    };
    assert!(marker.replace(&raised, &version).await.unwrap());
    // The version read before the replace no longer is the mark's.
    assert!(!marker.replace(&other, &version).await.unwrap());
    let Marked::Present(read, _) = marker.read().await.unwrap() else {
        panic!("not marked");
    };
    assert_eq!(read, raised);
    // The bucket holds the other tests' objects, and this mark is not one of them.
    assert!(marker.holds_objects().await.unwrap());

    assert!(send(reqwest::Method::DELETE, &key, b"").await.is_success());
}

#[tokio::test]
async fn reads_what_is_not_a_mark_as_unreadable() {
    let key = fresh_key();
    let marker = marker(&key);
    let unstamped = br#"{"installation": "one", "highest_repository": 3}"#;
    let misstamped = br#"{"installation": "one", "highest_repository": 3, "stamp": "ABC"}"#;
    for body in [&b"{\"installation\": 1}"[..], unstamped, misstamped] {
        assert!(send(reqwest::Method::PUT, &key, body).await.is_success());

        assert!(matches!(
            marker.read().await.unwrap(),
            Marked::Unreadable(_)
        ));
        assert!(
            !marker
                .create(&StoreMark {
                    installation: "one".to_owned(),
                    highest_repository: 0,
                    stamp: Stamp(1),
                })
                .await
                .unwrap()
        );
    }

    assert!(send(reqwest::Method::DELETE, &key, b"").await.is_success());
}
