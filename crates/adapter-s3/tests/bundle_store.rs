//! The S3 bundle store against the RustFS the checks run (`dev/test.env`). Each test writes under
//! a prefix no other test uses, and removes what it wrote.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use adapter_s3::{S3BundleStore, Timeouts};
use app::domain::store::address::Address;
use app::port::driven::organisation::bundle_store::{BundleFile, BundleStore};

#[cfg(test)]
fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set; run through `make test`"))
}

/// A layout under a prefix drawn from the time and the process, so that runs do not meet.
#[cfg(test)]
fn store(name: &str) -> S3BundleStore {
    let clock = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    S3BundleStore::new(
        &env("CODEHUB_TEST_S3_ENDPOINT"),
        &env("CODEHUB_TEST_S3_REGION"),
        &env("CODEHUB_TEST_S3_BUCKET"),
        &format!("test/{name}-{}-{clock}", std::process::id()),
        &env("CODEHUB_TEST_S3_ACCESS_KEY"),
        &env("CODEHUB_TEST_S3_SECRET_KEY"),
        Timeouts {
            connect: Duration::from_secs(5),
            read: Duration::from_secs(10),
        },
    )
    .unwrap()
}

#[tokio::test]
async fn replaces_the_index_only_where_it_holds_what_was_read() {
    let store = store("replaced");

    assert!(
        store
            .replace(BundleFile::Index, None, b"first".to_vec())
            .await
            .unwrap()
    );
    assert!(
        !store
            .replace(BundleFile::Index, None, b"again".to_vec())
            .await
            .unwrap()
    );
    assert!(
        !store
            .replace(BundleFile::Index, Some(b"other"), b"second".to_vec())
            .await
            .unwrap()
    );
    assert!(
        store
            .replace(BundleFile::Index, Some(b"first"), b"second".to_vec())
            .await
            .unwrap()
    );
    assert_eq!(
        store.read(BundleFile::Index).await.unwrap(),
        Some(b"second".to_vec())
    );
    store.remove(BundleFile::Index).await.unwrap();
}

#[tokio::test]
async fn lists_each_blob_with_when_it_was_written() {
    let store = store("listed");
    let blob = Address::of(b"blob");
    store
        .write(BundleFile::Blob(blob), b"blob".to_vec())
        .await
        .unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let listed = store.blobs().await.unwrap();

    assert_eq!(listed.len(), 1);
    let found = listed.first().unwrap();
    assert_eq!(found.digest, blob);
    assert!(u64::try_from(found.written).unwrap().abs_diff(now) < 600);
    store.remove(BundleFile::Blob(blob)).await.unwrap();
}
