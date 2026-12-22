use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use app::port::driven::tenancy::bundle_store::{BundleFile, BundleStore, BundleStoreError};

/// A bundle layout in one directory, created as its files are written.
///
/// Its I/O blocks the calling thread: it serves an operator's command, which does one thing at a
/// time.
pub struct FilesystemBundleStore {
    root: PathBuf,
}

impl FilesystemBundleStore {
    /// The layout in the directory `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, file: BundleFile) -> PathBuf {
        self.root.join(relative(file))
    }
}

/// Where a layout keeps `file`.
fn relative(file: BundleFile) -> String {
    match file {
        BundleFile::Marker => "oci-layout".to_owned(),
        BundleFile::Index => "index.json".to_owned(),
        BundleFile::Blob(digest) => {
            let digest = digest.to_string();
            let hex = digest.strip_prefix("sha256:").unwrap_or(&digest);
            format!("blobs/sha256/{hex}")
        }
    }
}

fn failed(path: &Path, error: &std::io::Error) -> BundleStoreError {
    BundleStoreError(format!("{}: {error}", path.display()))
}

/// Writes `bytes` beside `path` and renames the result over it, durably.
fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let partial = path.with_extension("partial");
    let mut file = fs::File::create(&partial)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&partial, path)?;
    fs::File::open(parent)?.sync_all()
}

#[async_trait::async_trait]
impl BundleStore for FilesystemBundleStore {
    async fn read(&self, file: BundleFile) -> Result<Option<Vec<u8>>, BundleStoreError> {
        let path = self.path(file);
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(failed(&path, &error)),
        }
    }

    async fn write(&self, file: BundleFile, bytes: Vec<u8>) -> Result<(), BundleStoreError> {
        let path = self.path(file);
        replace(&path, &bytes).map_err(|error| failed(&path, &error))
    }
}
