//! The cache refs of a workspace instance, through the PostgreSQL adapters.

#[cfg(test)]
pub mod common;

use app::domain::checks::check::{CheckId, CheckScope};
use app::domain::checks::job::{CacheKey, CacheRef};
use app::domain::source::address::Address;
use app::domain::source::path::{Path, Prefix};
use app::port::driven::checks::cache_refs::CacheRefs;
use common::Harness;
use test_support::contract::{Deployment, cache_refs};

#[tokio::test]
async fn seeding_copies_mains_ref_and_leaves_it() {
    cache_refs::seeding_copies_mains_ref_and_leaves_it::<Harness>().await;
}

#[tokio::test]
async fn a_seeded_ref_is_not_seeded_again() {
    cache_refs::a_seeded_ref_is_not_seeded_again::<Harness>().await;
}

#[tokio::test]
async fn a_move_from_a_stale_tree_leaves_the_newer_tree() {
    cache_refs::a_move_from_a_stale_tree_leaves_the_newer_tree::<Harness>().await;
}

#[tokio::test]
async fn removal_removes_only_that_instances_refs() {
    cache_refs::removal_removes_only_that_instances_refs::<Harness>().await;
}

/// A check whose scope holds a thousand long prefixes, each with a part that does not repeat, keeps
/// and reads back its cache ref: the key holds the scope's digest, not the scope, which no B-tree
/// entry could hold.
#[tokio::test]
async fn a_ref_of_a_scope_of_a_thousand_long_prefixes_is_kept_and_read() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let prefixes = (0..1_000_u32).map(|n| {
        let unique = Address::of(&n.to_be_bytes());
        let path: Path = format!("services/backend/modules/{unique}/src/generated")
            .parse()
            .unwrap();
        Prefix::new(path.components().to_vec())
    });
    let key = CacheKey {
        check: CheckId {
            folder: Prefix::whole(),
            name: "build".parse().unwrap(),
        },
        scope: CheckScope::new(prefixes),
        path: "target".parse().unwrap(),
    };
    assert_eq!(key.scope.prefixes().count(), 1_000);
    let kept = CacheRef {
        tree: Address::of(b"tree"),
        changeset: Address::of(b"changeset"),
        declared: Address::of(b"declared"),
    };
    let refs = harness.cache_refs();

    assert!(
        refs.advance_cache_ref(repo.id, &key, None, kept)
            .await
            .unwrap()
    );
    assert_eq!(refs.cache_ref(repo.id, &key).await.unwrap(), Some(kept));
    assert_eq!(
        refs.folder_cache_refs(repo.id, &Prefix::whole(), &key.path)
            .await
            .unwrap(),
        vec![(key.clone(), kept)]
    );
    // Another scope's ref of the same check and path is another ref.
    let narrower = CacheKey {
        scope: CheckScope::new(key.scope.prefixes().take(1).cloned()),
        ..key.clone()
    };
    assert_eq!(refs.cache_ref(repo.id, &narrower).await.unwrap(), None);
}
