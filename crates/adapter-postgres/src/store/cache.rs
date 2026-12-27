//! What never changes in the store, kept in the process: folders by their address, and a commit's
//! root and skip list entry by its identifier (ADR 0113 "Writing"). A landing whose folders are
//! here reads none of them from the database.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::ancestry::Skip;

/// The most bytes one generation holds, and so half of what the cache holds.
const GENERATION: usize = 32 * 1024 * 1024;

/// What an entry costs beside a folder's encoding: its key, its value and the map's own.
const ENTRY: usize = 160;

/// A kind of value; a folder's address and a commit's identifier are different names even where
/// they are equal.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Folder,
    Root,
    Skip,
}

type Key = (Kind, RepositoryId, Address);

#[derive(Clone)]
enum Value {
    /// A folder's encoding, which is a fraction of what it is decoded to.
    Folder(Arc<[u8]>),
    Root(Address),
    Skip(Skip),
}

impl Value {
    fn weight(&self) -> usize {
        match self {
            Self::Folder(encoding) => ENTRY + encoding.len(),
            Self::Root(_) | Self::Skip(_) => ENTRY,
        }
    }
}

/// Two generations: a value read or written goes to the young one, and where that is full it
/// becomes the old one, whose values not read since are dropped.
#[derive(Default)]
struct Generations {
    young: HashMap<Key, Value>,
    old: HashMap<Key, Value>,
    weight: usize,
}

impl Generations {
    fn insert(&mut self, key: Key, value: Value) {
        let weight = value.weight();
        if weight > GENERATION {
            return;
        }
        if self.weight + weight > GENERATION {
            self.old = std::mem::take(&mut self.young);
            self.weight = 0;
        }
        if self.young.insert(key, value).is_none() {
            self.weight += weight;
        }
    }

    fn get(&mut self, key: Key) -> Option<Value> {
        if let Some(value) = self.young.get(&key) {
            return Some(value.clone());
        }
        let value = self.old.remove(&key)?;
        self.insert(key, value.clone());
        Some(value)
    }
}

/// Between which two clearings a value was read or written.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(crate) struct Era(u64);

/// The values, at most 64 MiB of them, and the era they are of.
#[derive(Default)]
pub(crate) struct StoreCache {
    kept: Mutex<(Era, Generations)>,
}

impl StoreCache {
    fn lock(&self) -> MutexGuard<'_, (Era, Generations)> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The era now, which whoever keeps a value asks for before reading or writing it in the
    /// database.
    pub(crate) fn era(&self) -> Era {
        self.lock().0
    }

    fn get(&self, kind: Kind, repository: RepositoryId, address: Address) -> Option<Value> {
        self.lock().1.get((kind, repository, address))
    }

    /// Keeps `value`, unless the cache was cleared after `era`: the value may then be one that
    /// only the primary before has.
    fn put(&self, era: Era, key: Key, value: Value) {
        let mut kept = self.lock();
        if kept.0 == era {
            kept.1.insert(key, value);
        }
    }

    /// The encoding of the folder at `address`.
    pub(crate) fn folder(&self, repository: RepositoryId, address: Address) -> Option<Arc<[u8]>> {
        match self.get(Kind::Folder, repository, address) {
            Some(Value::Folder(encoding)) => Some(encoding),
            _ => None,
        }
    }

    /// Keeps `encoding`, the folder at `address`, which is stored.
    pub(crate) fn put_folder(
        &self,
        era: Era,
        repository: RepositoryId,
        address: Address,
        encoding: Arc<[u8]>,
    ) {
        self.put(
            era,
            (Kind::Folder, repository, address),
            Value::Folder(encoding),
        );
    }

    /// The root of the commit `id`.
    pub(crate) fn root(&self, repository: RepositoryId, id: Address) -> Option<Address> {
        match self.get(Kind::Root, repository, id) {
            Some(Value::Root(root)) => Some(root),
            _ => None,
        }
    }

    /// Keeps `root`, the root of the commit `id`, which is stored.
    pub(crate) fn put_root(&self, era: Era, repository: RepositoryId, id: Address, root: Address) {
        self.put(era, (Kind::Root, repository, id), Value::Root(root));
    }

    /// The skip list entry of the commit `id`.
    pub(crate) fn skip(&self, repository: RepositoryId, id: Address) -> Option<Skip> {
        match self.get(Kind::Skip, repository, id) {
            Some(Value::Skip(skip)) => Some(skip),
            _ => None,
        }
    }

    /// Keeps `skip`, the skip list entry of the commit `id`, which is stored.
    pub(crate) fn put_skip(&self, era: Era, repository: RepositoryId, id: Address, skip: Skip) {
        self.put(era, (Kind::Skip, repository, id), Value::Skip(skip));
    }

    /// Drops every value and begins the next era: a new primary may lack what the one before it had acknowledged, and what
    /// is kept here is taken to be stored.
    pub(crate) fn clear(&self) {
        let mut kept = self.lock();
        kept.0 = Era(kept.0.0.wrapping_add(1));
        kept.1 = Generations::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPOSITORY: RepositoryId = RepositoryId::new(1);

    fn folder(bytes: usize) -> Arc<[u8]> {
        vec![0; bytes].into()
    }

    fn at(n: usize) -> Address {
        Address::of(&n.to_be_bytes())
    }

    #[test]
    fn a_value_is_found_under_its_own_kind_and_repository_alone() {
        let cache = StoreCache::default();
        cache.put_root(cache.era(), REPOSITORY, at(1), at(2));

        assert_eq!(cache.root(REPOSITORY, at(1)), Some(at(2)));
        assert_eq!(cache.skip(REPOSITORY, at(1)), None);
        assert_eq!(cache.folder(REPOSITORY, at(1)), None);
        assert_eq!(cache.root(RepositoryId::new(2), at(1)), None);
    }

    #[test]
    fn what_is_kept_is_bounded_and_what_is_read_outlives_what_is_not() {
        let cache = StoreCache::default();
        let size = GENERATION / 8;
        for n in 0..40 {
            cache.put_folder(cache.era(), REPOSITORY, at(n), folder(size));
            assert!(cache.folder(REPOSITORY, at(0)).is_some(), "after {n}");
        }

        let kept = (0..40)
            .filter(|n| cache.folder(REPOSITORY, at(*n)).is_some())
            .count();
        assert!(kept <= 16, "{kept} of {size} bytes each");
        assert_eq!(cache.folder(REPOSITORY, at(1)), None);
    }

    #[test]
    fn a_folder_larger_than_a_generation_is_not_kept_and_drops_nothing() {
        let cache = StoreCache::default();
        cache.put_folder(cache.era(), REPOSITORY, at(1), folder(1));
        cache.put_folder(cache.era(), REPOSITORY, at(2), folder(GENERATION));

        assert!(cache.folder(REPOSITORY, at(1)).is_some());
        assert_eq!(cache.folder(REPOSITORY, at(2)), None);
    }

    #[test]
    fn a_cleared_cache_holds_nothing() {
        let cache = StoreCache::default();
        cache.put_folder(cache.era(), REPOSITORY, at(1), folder(1));
        cache.put_skip(cache.era(), REPOSITORY, at(1), Skip::ROOT);

        cache.clear();

        assert_eq!(cache.folder(REPOSITORY, at(1)), None);
        assert_eq!(cache.skip(REPOSITORY, at(1)), None);
    }

    #[test]
    fn a_value_read_before_a_clearing_is_not_kept_after_it() {
        let cache = StoreCache::default();
        let before = cache.era();

        cache.clear();
        cache.put_root(before, REPOSITORY, at(1), at(2));
        cache.put_root(cache.era(), REPOSITORY, at(3), at(4));

        assert_eq!(cache.root(REPOSITORY, at(1)), None);
        assert_eq!(cache.root(REPOSITORY, at(3)), Some(at(4)));
    }
}
