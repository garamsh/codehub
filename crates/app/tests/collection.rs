//! Collection (ADR 0083) through the in-memory adapters.

#[cfg(test)]
pub mod common;

use std::sync::Arc;

use adapter_memory::MemoryRepositoryDirectory;
use app::port::driven::store::collection_marks::CollectionMarks;
use app::port::driven::store::object_store::ObjectStore;
use app::use_case::environment::BackgroundEnvironment;
use app::use_case::organisation::ownership::Ownership;
use app::use_case::store::collection::{
    CollectionPorts, CollectionSettings, Collections, GRACE, RETRY, Swept,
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
async fn an_accepted_upload_outlives_the_grace_and_is_recorded_as_it_is() {
    collection::an_accepted_upload_outlives_the_grace_and_is_recorded_as_it_is::<Harness>().await;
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

#[tokio::test]
async fn a_tree_a_file_holds_the_bytes_of_is_still_followed() {
    collection::a_tree_a_file_holds_the_bytes_of_is_still_followed::<Harness>().await;
}

#[tokio::test]
async fn the_chunks_of_a_chunked_file_are_kept() {
    collection::the_chunks_of_a_chunked_file_are_kept::<Harness>().await;
}

#[tokio::test]
async fn a_file_only_a_proposal_names_is_kept() {
    collection::a_file_only_a_proposal_names_is_kept::<Harness>().await;
}

#[tokio::test]
async fn a_file_only_a_release_names_is_kept() {
    collection::a_file_only_a_release_names_is_kept::<Harness>().await;
}

#[tokio::test]
async fn a_workspace_cache_ref_is_kept() {
    collection::a_workspace_cache_ref_is_kept::<Harness>().await;
}

#[tokio::test]
async fn a_chunk_list_that_cannot_be_read_fails_the_sweep_and_deletes_nothing() {
    collection::a_chunk_list_that_cannot_be_read_fails_the_sweep_and_deletes_nothing::<Harness>()
        .await;
}

#[tokio::test]
async fn a_tree_that_cannot_be_read_fails_the_sweep_and_deletes_nothing() {
    collection::a_tree_that_cannot_be_read_fails_the_sweep_and_deletes_nothing::<Harness>().await;
}

#[tokio::test]
async fn a_due_mark_on_a_live_object_is_removed_and_the_object_kept() {
    collection::a_due_mark_on_a_live_object_is_removed_and_the_object_kept::<Harness>().await;
}

#[tokio::test]
async fn a_sweep_renews_its_claim_while_it_reads_the_trees() {
    collection::a_sweep_renews_its_claim_while_it_reads_the_trees::<Harness>().await;
}

#[tokio::test]
async fn a_sweep_that_lost_its_claim_deletes_nothing() {
    collection::a_sweep_that_lost_its_claim_deletes_nothing::<Harness>().await;
}

#[tokio::test]
async fn what_every_run_was_sent_is_kept() {
    collection::what_every_run_was_sent_is_kept::<Harness>().await;
}

#[tokio::test]
async fn what_a_run_was_sent_and_reported_is_kept() {
    collection::what_a_run_was_sent_and_reported_is_kept::<Harness>().await;
}

#[tokio::test]
async fn a_job_s_output_tree_is_kept() {
    collection::a_job_s_output_tree_is_kept::<Harness>().await;
}

/// The schedule's sweeps of `harness` at `now`, with the store's ownership told by `ownership`.
#[cfg(test)]
fn collections(harness: &Harness, now: i64, ownership: Ownership) -> Collections<At> {
    Collections {
        schedule: Arc::new(harness.directory.collections()),
        ports: CollectionPorts {
            objects: harness.objects.clone(),
            marks: harness.marks.clone(),
            holds: harness.holds.clone(),
            log: harness.log.clone(),
            drafts: harness.drafts.clone(),
            cache_refs: harness.cache_refs.clone(),
            queue: harness.queue.clone(),
        },
        settings: CollectionSettings::default(),
        ownership: Arc::new(ownership),
        environment: Arc::new(At(now)),
    }
}

/// Whether the store is `harness`'s, as its installation asks.
#[cfg(test)]
fn ownership(harness: &Harness) -> Ownership {
    Ownership {
        installation: Arc::new(harness.directory.installation()),
        marker: Arc::new(harness.objects.marker()),
    }
}

/// The schedule's pass sweeps a due repository, then has nothing due until its interval is over.
#[tokio::test]
async fn a_pass_sweeps_the_due_repository_and_then_waits_for_its_interval() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    ownership(&harness).check().await.unwrap();
    repo.upload("abandoned").await;
    let now = RealTime.now() + i64::try_from(GRACE.as_secs()).unwrap() + 60;
    let collections = collections(&harness, now, ownership(&harness));

    assert_eq!(collections.pass().await, Swept::Done);
    assert_eq!(harness.marks.marks(repo.id).await.unwrap().len(), 1);
    assert_eq!(collections.pass().await, Swept::Idle);
}

/// A sweep of a store another installation marked neither marks nor deletes, and the repository is
/// tried again after the retry; once the store holds this installation's mark, it is swept.
#[tokio::test]
async fn a_sweep_of_a_store_another_installation_marked_marks_and_deletes_nothing() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let another = Ownership {
        installation: Arc::new(MemoryRepositoryDirectory::default().installation()),
        marker: Arc::new(harness.objects.marker()),
    };
    another.check().await.unwrap();
    let address = repo.upload("abandoned").await;
    let grace = i64::try_from(GRACE.as_secs()).unwrap();
    let now = RealTime.now() + grace + 60;

    let refused = collections(&harness, now, ownership(&harness));
    assert_eq!(refused.pass().await, Swept::Failed);
    assert!(harness.marks.marks(repo.id).await.unwrap().is_empty());
    assert!(harness.objects.exists(repo.id, address).await.unwrap());

    harness.objects.marker().erase();
    ownership(&harness).claim().await.unwrap();
    let later = now + i64::try_from(RETRY.as_secs()).unwrap();
    assert_eq!(
        collections(&harness, later, ownership(&harness))
            .pass()
            .await,
        Swept::Done
    );
    assert_eq!(harness.marks.marks(repo.id).await.unwrap().len(), 1);
}

/// An installation that starts with an empty database and an empty store marks the store as it
/// starts, so the objects its first repository writes at once do not leave the store unmarked:
/// the first sweep is done.
#[tokio::test]
async fn the_first_sweep_of_a_store_marked_as_the_installation_started_is_done() {
    let harness = Harness::start().await;
    assert_eq!(ownership(&harness).mark_if_empty().await, Ok(true));
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    repo.upload("abandoned").await;
    let now = RealTime.now() + i64::try_from(GRACE.as_secs()).unwrap() + 60;

    assert_eq!(
        collections(&harness, now, ownership(&harness)).pass().await,
        Swept::Done
    );
    assert_eq!(harness.marks.marks(repo.id).await.unwrap().len(), 1);
}
