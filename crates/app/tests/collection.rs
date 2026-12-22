//! Collection (ADR 0083) through the in-memory adapters.

#[cfg(test)]
pub mod common;

use std::sync::Arc;

use app::port::driven::source::collection_marks::CollectionMarks;
use app::use_case::environment::BackgroundEnvironment;
use app::use_case::source::collection::{
    CollectionPorts, CollectionSettings, Collections, GRACE, Swept,
};
use common::Harness;
use test_support::contract::{At, Deployment, RealTime, collection};

#[tokio::test]
async fn nothing_reachable_is_marked() {
    collection::nothing_reachable_is_marked::<Harness>().await;
}

#[tokio::test]
async fn an_abandoned_upload_is_deleted_a_grace_after_it_was_marked() {
    collection::an_abandoned_upload_is_deleted_a_grace_after_it_was_marked::<Harness>().await;
}

#[tokio::test]
async fn a_reference_between_the_passes_keeps_the_object() {
    collection::a_reference_between_the_passes_keeps_the_object::<Harness>().await;
}

#[tokio::test]
async fn a_claimed_object_is_answered_as_missing() {
    collection::a_claimed_object_is_answered_as_missing::<Harness>().await;
}

#[tokio::test]
async fn a_mark_is_removed_by_a_reference_until_it_is_claimed() {
    collection::a_mark_is_removed_by_a_reference_until_it_is_claimed::<Harness>().await;
}

/// The schedule's pass sweeps a due repository, then has nothing due until its interval is over.
#[tokio::test]
async fn a_pass_sweeps_the_due_repository_and_then_waits_for_its_interval() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    repo.upload("abandoned").await;
    let now = RealTime.now() + i64::try_from(GRACE.as_secs()).unwrap() + 60;
    let collections = Collections {
        schedule: Arc::new(harness.directory.collections()),
        ports: CollectionPorts {
            objects: harness.objects.clone(),
            marks: harness.marks.clone(),
            log: harness.log.clone(),
            drafts: harness.drafts.clone(),
            cache_refs: harness.cache_refs.clone(),
            queue: harness.queue.clone(),
        },
        settings: CollectionSettings::default(),
        environment: Arc::new(At(now)),
    };

    assert_eq!(collections.pass().await, Swept::Done);
    assert_eq!(harness.marks.marks(repo.id).await.unwrap().len(), 1);
    assert_eq!(collections.pass().await, Swept::Idle);
}
