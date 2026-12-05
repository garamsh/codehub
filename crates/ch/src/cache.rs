//! The user's object cache as `ch` uses it (ADR 0084), and the downloads that fill it.
//!
//! The cache is not state: where it fails, `ch` says so on stderr and goes on without it.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use object_cache::{Address, ObjectCache};
use reqwest::Client;

use crate::api::transfer;
use crate::failure::Failure;
use crate::wire::TransferGrant;

/// The bound where `CH_CACHE_MAX_BYTES` is unset.
const DEFAULT_LIMIT: u64 = 4 * 1024 * 1024 * 1024;

/// The objects `ch` keeps between invocations; none where the cache is off.
pub struct Cache(Option<Bounded>);

struct Bounded {
    store: ObjectCache,
    limit: u64,
    /// How many bytes the cache holds; unknown until this process first writes to it.
    size: Mutex<Option<u64>>,
}

impl Cache {
    /// The cache the environment describes: `$XDG_CACHE_HOME/ch/objects`, else
    /// `$HOME/.cache/ch/objects`, bounded by `CH_CACHE_MAX_BYTES`. It is off where the bound is 0
    /// or neither directory is set.
    ///
    /// # Errors
    ///
    /// Fails as a usage error where `CH_CACHE_MAX_BYTES` is not a number of bytes.
    pub fn from_environment(
        max_bytes: Option<OsString>,
        cache_home: Option<OsString>,
        home: Option<OsString>,
    ) -> Result<Self, Failure> {
        let limit = match max_bytes {
            None => DEFAULT_LIMIT,
            Some(text) => text
                .to_str()
                .and_then(|text| text.parse().ok())
                .ok_or_else(|| {
                    Failure::Usage(format!(
                        "CH_CACHE_MAX_BYTES is {text:?}, not a number of bytes"
                    ))
                })?,
        };
        let directory = directory(cache_home, home).filter(|_| limit > 0);
        Ok(directory.map_or(Self(None), |directory| Self::at(directory, limit)))
    }

    /// A cache in `directory` of at most `limit` bytes.
    fn at(directory: PathBuf, limit: u64) -> Self {
        Self(Some(Bounded {
            store: ObjectCache::new(directory, limit),
            limit,
            size: Mutex::new(None),
        }))
    }

    /// The bytes `grant` lets `ch` download, which enter the cache. Where the server named their
    /// address, `expected`, bytes that do not hash to it are refused.
    ///
    /// # Errors
    ///
    /// Fails where the download fails or its bytes are not the ones expected.
    pub async fn download(
        &self,
        http: &Client,
        grant: &TransferGrant,
        expected: Option<&str>,
    ) -> Result<Vec<u8>, Failure> {
        let bytes = transfer(http, grant, Vec::new()).await?;
        let address = Address::of(&bytes);
        if let Some(expected) = expected
            && address.to_string() != expected
        {
            return Err(Failure::Other(format!(
                "the object store's bytes are not those of {expected}"
            )));
        }
        self.keep(address, &bytes);
        Ok(bytes)
    }

    /// Adds `bytes`, whose address is `address`, evicting the least recently used objects where
    /// that takes the cache over its bound.
    pub fn keep(&self, address: Address, bytes: &[u8]) {
        let Some(cache) = &self.0 else {
            return;
        };
        if let Err(error) = cache.keep(address, bytes) {
            warn(&error);
        }
    }

    /// The bytes of the object the server named `address`, where the cache holds it.
    pub fn read(&self, address: &str) -> Option<Vec<u8>> {
        let (Some(cache), Ok(address)) = (&self.0, address.parse()) else {
            return None;
        };
        cache.store.read(address).unwrap_or_else(|error| {
            warn(&error);
            None
        })
    }

    /// Copies the object the server named `address` to `target`. Returns whether the cache held
    /// it.
    pub fn copy_to(&self, address: &str, target: &Path) -> bool {
        let (Some(cache), Ok(address)) = (&self.0, address.parse()) else {
            return false;
        };
        cache.store.take(address, target).unwrap_or_else(|error| {
            warn(&error);
            false
        })
    }
}

impl Bounded {
    fn keep(&self, address: Address, bytes: &[u8]) -> io::Result<()> {
        let length = bytes.len() as u64;
        if length > self.limit || !self.store.keep_bytes(address, bytes)? {
            return Ok(());
        }
        let mut size = self.size.lock().unwrap_or_else(PoisonError::into_inner);
        *size = Some(match *size {
            None => {
                self.store.clean()?;
                self.store.evict_to(self.limit)?
            }
            // Evicting a tenth below the bound spares a listing of the cache on every later write.
            Some(held) if held + length > self.limit => {
                self.store.evict_to(self.limit - self.limit / 10)?
            }
            Some(held) => held + length,
        });
        Ok(())
    }
}

fn warn(error: &io::Error) {
    eprintln!("ch: the object cache failed: {error}");
}

/// An empty or relative `XDG_CACHE_HOME` is ignored, as the XDG specification says.
fn directory(cache_home: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let base = cache_home
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            home.filter(|home| !home.is_empty())
                .map(|home| PathBuf::from(home).join(".cache"))
        })?;
    Some(base.join("ch").join("objects"))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use axum::Router;
    use axum::routing::get;

    use super::*;
    use crate::wire::TransferMethod;

    /// A new empty directory to work in.
    fn scratch() -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let directory = std::env::temp_dir().join(format!(
            "ch-cache-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    fn held(cache: &Cache, work: &Path, bytes: &[u8]) -> bool {
        cache.copy_to(&Address::of(bytes).to_string(), &work.join("target"))
    }

    /// A grant for a server that answers `body`.
    async fn serving(body: &'static str) -> TransferGrant {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/object", listener.local_addr().unwrap());
        let router = Router::new().route("/object", get(move || async move { body }));
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        TransferGrant {
            method: TransferMethod::Get,
            url,
            headers: Vec::new(),
            expires_at: 0,
        }
    }

    #[tokio::test]
    async fn a_corrupted_download_is_refused_and_never_enters_the_cache() {
        let work = scratch();
        let cache = Cache::at(work.join("objects"), u64::MAX);
        let grant = serving("tampered").await;
        let expected = Address::of(b"genuine").to_string();
        let http = Client::new();
        assert!(
            cache
                .download(&http, &grant, Some(&expected))
                .await
                .is_err()
        );
        assert!(!held(&cache, &work, b"genuine"));
        assert!(!held(&cache, &work, b"tampered"));
        // Control: the same bytes expected under their own address enter it.
        let own = Address::of(b"tampered").to_string();
        cache.download(&http, &grant, Some(&own)).await.unwrap();
        assert!(held(&cache, &work, b"tampered"));
        std::fs::remove_dir_all(&work).unwrap();
    }

    #[test]
    fn writes_past_the_bound_keep_the_size_within_it() {
        let work = scratch();
        let cache = Cache::at(work.join("objects"), 10);
        for bytes in [b"1111", b"2222", b"3333", b"4444"] {
            cache.keep(Address::of(bytes), bytes);
            let size: u64 = std::fs::read_dir(work.join("objects"))
                .unwrap()
                .map(|entry| entry.unwrap().metadata().unwrap().len())
                .sum();
            assert!(size <= 10, "{size}");
        }
        assert!(held(&cache, &work, b"4444"));
        assert!(!held(&cache, &work, b"1111"));
        std::fs::remove_dir_all(&work).unwrap();
    }

    #[test]
    fn a_bound_of_zero_caches_nothing_and_a_bound_that_is_no_number_is_refused() {
        let work = scratch();
        let home = Some(work.clone().into_os_string());
        let off = Cache::from_environment(Some("0".into()), home.clone(), None).unwrap();
        off.keep(Address::of(b"x"), b"x");
        assert!(!work.join("ch").exists());
        // Control: with a bound the same write creates the cache.
        let on = Cache::from_environment(None, home.clone(), None).unwrap();
        on.keep(Address::of(b"x"), b"x");
        assert!(held(&on, &work, b"x"));
        assert!(Cache::from_environment(Some("4G".into()), home, None).is_err());
        std::fs::remove_dir_all(&work).unwrap();
    }
}
