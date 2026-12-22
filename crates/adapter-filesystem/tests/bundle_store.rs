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
