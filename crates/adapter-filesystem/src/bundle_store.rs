use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use app::domain::source::address::Address;
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::tenancy::bundle_store::{
    BundleDestination, BundleFile, BundleStore, BundleStoreError,
};

/// A bundle layout in one directory, created as its files are written.
///
/// Its I/O runs on the runtime's blocking threads, since the `worker` role's backups share the
/// runtime with the role's other work.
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

/// Runs `work` on the runtime's blocking threads.
async fn blocking<T, F>(work: F) -> Result<T, BundleStoreError>
where
    F: FnOnce() -> Result<T, BundleStoreError> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| BundleStoreError(format!("the file system call stopped: {error}")))?
}

/// The digests of the blobs under `path`.
fn listed(path: &Path) -> Result<Vec<Address>, BundleStoreError> {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(failed(path, &error)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| failed(path, &error))?;
        // A file that is not named by a digest, as a write cut short leaves, is no blob.
        if let Some(name) = entry.file_name().to_str()
            && let Ok(digest) = Address::from_str(&format!("sha256:{name}"))
        {
            found.push(digest);
        }
    }
    Ok(found)
}

#[async_trait::async_trait]
impl BundleStore for FilesystemBundleStore {
    async fn read(&self, file: BundleFile) -> Result<Option<Vec<u8>>, BundleStoreError> {
        let path = self.path(file);
        blocking(move || match fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(failed(&path, &error)),
        })
        .await
    }

    async fn write(&self, file: BundleFile, bytes: Vec<u8>) -> Result<(), BundleStoreError> {
        let path = self.path(file);
        blocking(move || replace(&path, &bytes).map_err(|error| failed(&path, &error))).await
    }

    async fn blobs(&self) -> Result<Vec<Address>, BundleStoreError> {
        let path = self.root.join("blobs/sha256");
        blocking(move || listed(&path)).await
    }

    async fn remove(&self, file: BundleFile) -> Result<(), BundleStoreError> {
        let path = self.path(file);
        blocking(move || match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(failed(&path, &error)),
        })
        .await
    }
}

/// Backup layouts in one directory each, `<root>/<repository id>/`.
pub struct FilesystemBundleDestination {
    root: PathBuf,
}

impl FilesystemBundleDestination {
    /// The layouts under the directory `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
}

impl BundleDestination for FilesystemBundleDestination {
    fn layout(&self, repository: RepositoryId) -> Arc<dyn BundleStore> {
        Arc::new(FilesystemBundleStore::new(
            self.root.join(repository.value().to_string()),
        ))
    }
}
