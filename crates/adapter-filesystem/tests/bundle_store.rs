//! The filesystem bundle store over a directory under cargo's temporary directory.

use std::path::PathBuf;

use adapter_filesystem::FilesystemBundleStore;
use app::domain::source::address::Address;
use app::port::driven::tenancy::bundle_store::{BundleFile, BundleStore};

#[tokio::test]
async fn keeps_each_file_where_an_image_layout_has_it() {
    let root =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("layout-{}", std::process::id()));
    let store = FilesystemBundleStore::new(&root);
    let blob = Address::of(b"blob");
    assert_eq!(store.read(BundleFile::Index).await.unwrap(), None);

    for (file, bytes) in [
        (BundleFile::Index, b"first".as_slice()),
        (BundleFile::Index, b"second"),
        (BundleFile::Blob(blob), b"blob"),
    ] {
        store.write(file, bytes.to_vec()).await.unwrap();
    }

    assert_eq!(std::fs::read(root.join("index.json")).unwrap(), b"second");
    let hex = blob.to_string().replace("sha256:", "");
    assert_eq!(
        std::fs::read(root.join("blobs/sha256").join(hex)).unwrap(),
        b"blob"
    );
    assert_eq!(
        store.read(BundleFile::Blob(blob)).await.unwrap(),
        Some(b"blob".to_vec())
    );
}

#[tokio::test]
async fn lists_the_blobs_by_digest_and_removes_a_file_held_or_not() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("listed-layout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let store = FilesystemBundleStore::new(&root);
    assert_eq!(store.blobs().await.unwrap(), Vec::new());

    let kept = Address::of(b"kept");
    let removed = Address::of(b"removed");
    for blob in [kept, removed] {
        store
            .write(BundleFile::Blob(blob), b"bytes".to_vec())
            .await
            .unwrap();
    }
    // What a write cut short leaves beside the blobs is not listed.
    std::fs::write(root.join("blobs/sha256/cut.partial"), b"part").unwrap();
    let mut listed = store.blobs().await.unwrap();
    listed.sort();
    let mut expected = vec![kept, removed];
    expected.sort();
    assert_eq!(listed, expected);

    store.remove(BundleFile::Blob(removed)).await.unwrap();
    store.remove(BundleFile::Blob(removed)).await.unwrap();
    store.remove(BundleFile::Index).await.unwrap();
    assert_eq!(store.blobs().await.unwrap(), vec![kept]);
}

#[tokio::test]
async fn keeps_each_repository_s_backups_in_a_directory_named_by_its_identifier() {
    use adapter_filesystem::FilesystemBundleDestination;
    use app::domain::tenancy::repository::RepositoryId;
    use app::port::driven::tenancy::bundle_store::BundleDestination;

    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("destination-{}", std::process::id()));
    let destination = FilesystemBundleDestination::new(&root);
    destination
        .layout(RepositoryId::new(42))
        .write(BundleFile::Index, b"index".to_vec())
        .await
        .unwrap();
    assert_eq!(std::fs::read(root.join("42/index.json")).unwrap(), b"index");
}
