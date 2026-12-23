//! The npm registries through the PostgreSQL adapters.

#[cfg(test)]
pub mod common;

use common::Harness;
use test_support::contract::npm;

#[tokio::test]
async fn a_published_version_is_read_back() {
    npm::a_published_version_is_read_back::<Harness>().await;
}

#[tokio::test]
async fn the_repository_field_must_name_a_repository_of_the_organisation() {
    npm::the_repository_field_must_name_a_repository_of_the_organisation::<Harness>().await;
}

#[tokio::test]
async fn the_integrity_is_required_and_checked() {
    npm::the_integrity_is_required_and_checked::<Harness>().await;
}

#[tokio::test]
async fn a_version_is_published_once() {
    npm::a_version_is_published_once::<Harness>().await;
}

#[tokio::test]
async fn a_name_belongs_to_the_repository_that_first_published_it() {
    npm::a_name_belongs_to_the_repository_that_first_published_it::<Harness>().await;
}

#[tokio::test]
async fn a_package_is_read_with_image_pull_and_published_with_image_push() {
    npm::a_package_is_read_with_image_pull_and_published_with_image_push::<Harness>().await;
}

#[tokio::test]
async fn only_who_may_publish_nothing_is_refused_before_the_publication_is_read() {
    npm::only_who_may_publish_nothing_is_refused_before_the_publication_is_read::<Harness>().await;
}

#[tokio::test]
async fn dist_tags_point_at_published_versions() {
    npm::dist_tags_point_at_published_versions::<Harness>().await;
}

#[tokio::test]
async fn a_deleted_repository_hides_its_packages_and_keeps_their_names() {
    npm::a_deleted_repository_hides_its_packages_and_keeps_their_names::<Harness>().await;
}
