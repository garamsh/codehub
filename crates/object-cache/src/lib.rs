//! A cache of objects by address: files named by their digest under a directory, from which
//! working files are copied (ADR 0051, ADR 0084). Its operations block; an asynchronous caller
//! runs them off its worker threads.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use sha2::{Digest, Sha256};

mod address;

pub use address::{Address, AddressError};

/// A directory of objects, each a file named by the hex digest of its bytes.
pub struct ObjectCache {
    dir: PathBuf,
    limit: u64,
}

impl ObjectCache {
    /// A cache in `dir` that [`evict`](Self::evict) keeps within `limit` bytes.
    #[must_use]
    pub const fn new(dir: PathBuf, limit: u64) -> Self {
        Self { dir, limit }
    }

    fn path_of(&self, address: Address) -> PathBuf {
        self.dir.join(name_of(address))
    }

    /// Copies the object at `address` to `target`, by reflink where the filesystem offers one,
    /// and counts it as used. Returns whether the cache held it. An object whose bytes no longer
    /// hash to its address is removed, not served: the call reports a miss and `target` is left
    /// absent.
    ///
    /// # Errors
    ///
    /// An I/O error other than the object being absent.
    pub fn take(&self, address: Address, target: &Path) -> io::Result<bool> {
        let source = self.path_of(address);
        // `fs::copy` uses `copy_file_range`, which shares the blocks on a filesystem that can.
        match fs::copy(&source, target) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound && !source.exists() => {
                return Ok(false);
            }
            Err(error) => return Err(error),
        }
        if address_of_file(target)? != address {
            fs::remove_file(target)?;
            remove_if_present(&source)?;
            return Ok(false);
        }
        match touch(&source) {
            // Another process evicted the object after it was copied.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            result => result?,
        }
        Ok(true)
    }

    /// The bytes of the object at `address`, counted as used; `None` where the cache does not
    /// hold it. As with [`take`](Self::take), an object whose bytes no longer hash to its address
    /// is removed, not served.
    ///
    /// # Errors
    ///
    /// An I/O error other than the object being absent.
    pub fn read(&self, address: Address) -> io::Result<Option<Vec<u8>>> {
        let source = self.path_of(address);
        let bytes = match fs::read(&source) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if Address::of(&bytes) != address {
            remove_if_present(&source)?;
            return Ok(None);
        }
        match touch(&source) {
            // Another process evicted the object after it was read.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            result => result?,
        }
        Ok(Some(bytes))
    }

    /// Adds the file at `from`, whose bytes the caller has checked against `address`.
    ///
    /// # Errors
    ///
    /// An I/O error while copying.
    pub fn keep(&self, address: Address, from: &Path) -> io::Result<()> {
        self.store(address, |partial| fs::copy(from, partial).map(drop))
    }

    /// Adds `bytes` if they hash to `address`. Returns whether they did: bytes that do not are
    /// not stored.
    ///
    /// # Errors
    ///
    /// An I/O error while writing.
    pub fn keep_bytes(&self, address: Address, bytes: &[u8]) -> io::Result<bool> {
        if Address::of(bytes) != address {
            return Ok(false);
        }
        self.store(address, |partial| fs::write(partial, bytes))?;
        Ok(true)
    }

    /// Fills a partial file with `fill`, then renames it to the object's name, as last used now.
    fn store(
        &self,
        address: Address,
        fill: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let name = name_of(address);
        let partial = self.dir.join(format!("tmp-{}-{name}", std::process::id()));
        let stored = fill(&partial)
            .and_then(|()| touch(&partial))
            .and_then(|()| fs::rename(&partial, self.dir.join(&name)));
        if stored.is_err() {
            remove_if_present(&partial)?;
        }
        stored
    }

    /// Removes the partial files a process that was killed while keeping an object left behind,
    /// those not changed for an hour. A newer one may belong to a process that is running.
    ///
    /// # Errors
    ///
    /// An I/O error while listing or removing.
    pub fn clean(&self) -> io::Result<()> {
        for entry in self.entries()? {
            let entry = entry?;
            if !entry.file_name().to_string_lossy().starts_with("tmp-") {
                continue;
            }
            // Another process may have renamed or removed it since the listing.
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.modified()?.elapsed().unwrap_or_default() >= PARTIAL_AGE {
                remove_if_present(&entry.path())?;
            }
        }
        Ok(())
    }

    /// Removes the least recently used objects until the cache holds at most its limit.
    ///
    /// # Errors
    ///
    /// An I/O error while listing or removing.
    pub fn evict(&self) -> io::Result<()> {
        self.evict_to(self.limit).map(drop)
    }

    /// Removes the least recently used objects until the cache holds at most `size` bytes, and
    /// returns how many it then holds.
    ///
    /// # Errors
    ///
    /// An I/O error while listing or removing.
    pub fn evict_to(&self, size: u64) -> io::Result<u64> {
        let mut objects = Vec::new();
        let mut total = 0_u64;
        for entry in self.entries()? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if format!("sha256:{name}").parse::<Address>().is_err() {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            total += metadata.len();
            objects.push((metadata.modified()?, name, metadata.len()));
        }
        objects.sort();
        for (_, name, length) in objects {
            if total <= size {
                break;
            }
            remove_if_present(&self.dir.join(name))?;
            total -= length;
        }
        Ok(total)
    }

    /// The entries of the cache's directory; none where it was never written.
    fn entries(&self) -> io::Result<impl Iterator<Item = io::Result<fs::DirEntry>>> {
        match fs::read_dir(&self.dir) {
            Ok(entries) => Ok(Some(entries).into_iter().flatten()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None.into_iter().flatten()),
            Err(error) => Err(error),
        }
    }
}

/// How long a partial file stands unchanged before it is taken for a dead process's.
const PARTIAL_AGE: std::time::Duration = std::time::Duration::from_secs(60 * 60);

fn name_of(address: Address) -> String {
    address.to_string().replace("sha256:", "")
}

fn address_of_file(path: &Path) -> io::Result<Address> {
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            return Ok(Address::new(hash.finalize().into()));
        }
        hash.update(buffer.get(..count).unwrap_or_default());
    }
}

/// Marks the file as used now.
fn touch(path: &Path) -> io::Result<()> {
    fs::File::options()
        .write(true)
        .open(path)?
        .set_modified(SystemTime::now())
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests;
