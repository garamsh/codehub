//! Deleting and undeleting repositories and organisations (ADR 0072), through the repositories
//! port: what a tombstone hides, the name it holds, who may leave one and what it reports.

use crate::contract::access::Admin;
use crate::contract::runner_deployment::{RunnerDeployment, organisation, runner};
use crate::contract::{Deployment, draft};
use app::domain::checks::check::Command;
use app::domain::checks::run::RunState;
use app::domain::organisation::deletion::Retention;
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::port::driven::organisation::authorisation_decision::Action;
use app::port::driven::organisation::directory_changes::ChangeKind;
use app::port::driven::organisation::directory_outbox::DirectoryOutbox;
use app::port::driven::organisation::membership::{Access, Role};
use app::port::driven::organisation::repository_directory::DirectoryError;
use app::port::driving::checks::jobs::Jobs;
use app::port::driving::checks::runs::{Runs, StartRun};
use app::port::driving::organisation::AccessError;
use app::port::driving::organisation::repositories::{Repositories, RepositoriesError};

/// When the scenarios delete.
const NOW: i64 = 1_000;

fn app_repository() -> RepositoryName {
    "app".parse().unwrap()
}

fn not_found(result: &Result<impl std::fmt::Debug, RepositoriesError>) -> bool {
    matches!(
        result,
        Err(RepositoriesError::Directory(
            DirectoryError::RepositoryNotFound(..)
        ))
    )
}

fn held_until(result: &Result<impl std::fmt::Debug, RepositoriesError>, due: i64) -> bool {
    matches!(result, Err(RepositoriesError::NameHeld { purge_at, .. }) if *purge_at == due)
}

/// A deleted repository is found by no lookup, holds its name, and comes back under the same
/// identifier; what is not deleted cannot be undeleted.
pub async fn a_deleted_repository_is_unknown_and_holds_its_name<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let acme: OrganisationName = organisation("acme");
    let repositories = harness.repositories();
    assert!(
        repositories
            .undelete_repository(&ada, &acme, &app_repository())
            .await
            .is_err()
    );

    let due = repositories
        .delete_repository(&ada, &acme, &app_repository(), NOW)
        .await
        .unwrap();

    assert_eq!(due, Retention::default().purge_at(NOW));
    let found = repositories
        .find_repository(&ada, &acme, &app_repository())
        .await;
    assert!(not_found(&found), "{found:?}");
    let again = repositories
        .delete_repository(&ada, &acme, &app_repository(), NOW)
        .await;
    assert!(again.is_err());
    let created = repositories
        .create_repository(&ada, &acme, &app_repository())
        .await;
    assert!(held_until(&created, due), "{created:?}");

    let restored = repositories
        .undelete_repository(&ada, &acme, &app_repository())
        .await
        .unwrap();

    assert_eq!(restored, repo.id);
    assert_eq!(
        repositories
            .find_repository(&ada, &acme, &app_repository())
            .await
            .unwrap(),
        repo.id
    );
}

/// A deletion writes its entry to the outbox and an undeletion writes the creation again.
pub async fn deletion_and_undeletion_are_written_to_the_outbox<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let acme = organisation("acme");
    let repositories = harness.repositories();

    repositories
        .delete_repository(&ada, &acme, &app_repository(), NOW)
        .await
        .unwrap();
    repositories
        .undelete_repository(&ada, &acme, &app_repository())
        .await
        .unwrap();

    let entries = harness
        .outbox()
        .claim(Some(repo.id), NOW, 30)
        .await
        .unwrap();
    assert_eq!(
        entries.iter().map(|entry| entry.kind).collect::<Vec<_>>(),
        vec![
            ChangeKind::Created,
            ChangeKind::Deleted,
            ChangeKind::Created
        ]
    );
}

/// Only an admin deletes: a member who may read is refused, and a stranger learns of nothing.
pub async fn only_an_admin_deletes<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let eve = harness.caller("eve").await;
    harness.repository(&ada, "acme").await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    admin.grant(&bob, "", Access::Write).await;
    admin.grant(&bob, "", Access::Read).await;
    let acme = organisation("acme");
    let repositories = harness.repositories();

    let member = repositories
        .delete_repository(&bob, &acme, &app_repository(), NOW)
        .await;
    let stranger = repositories
        .delete_repository(&eve, &acme, &app_repository(), NOW)
        .await;
    let whole = repositories.delete_organisation(&bob, &acme, NOW).await;

    assert!(
        matches!(
            member,
            Err(RepositoriesError::Access(AccessError::Denied(
                Action::DeleteRepository
            )))
        ),
        "{member:?}"
    );
    assert!(
        matches!(
            stranger,
            Err(RepositoriesError::Directory(
                DirectoryError::RepositoryNotFound(..)
            ))
        ),
        "{stranger:?}"
    );
    assert!(
        matches!(
            whole,
            Err(RepositoriesError::Access(AccessError::Denied(
                Action::DeleteOrganisation
            )))
        ),
        "{whole:?}"
    );
}

/// Undeleting an organisation brings back the repositories deleted with it and no other; while it
/// is deleted its name is held.
pub async fn undeleting_an_organisation_restores_what_was_deleted_with_it<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let acme = organisation("acme");
    let earlier: RepositoryName = "earlier".parse().unwrap();
    let repositories = harness.repositories();
    repositories
        .create_repository(&ada, &acme, &earlier)
        .await
        .unwrap();
    repositories
        .delete_repository(&ada, &acme, &earlier, NOW)
        .await
        .unwrap();

    let due = repositories
        .delete_organisation(&ada, &acme, NOW)
        .await
        .unwrap();

    let hidden = repositories
        .find_repository(&ada, &acme, &app_repository())
        .await;
    assert!(not_found(&hidden), "{hidden:?}");
    let recreated = repositories.create_organisation(&ada, &acme).await;
    assert!(held_until(&recreated, due), "{recreated:?}");

    repositories
        .undelete_organisation(&ada, &acme)
        .await
        .unwrap();

    assert_eq!(
        repositories
            .find_repository(&ada, &acme, &app_repository())
            .await
            .unwrap(),
        repo.id
    );
    let still = repositories.find_repository(&ada, &acme, &earlier).await;
    assert!(not_found(&still), "{still:?}");
}

/// A deletion cancels the repository's queued run, no runner claims it, and undeleting leaves it
/// cancelled.
pub async fn deleting_cancels_queued_work_for_good<H: RunnerDeployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let acme = organisation("acme");
    let ci = runner(&harness, &ada, &acme, "ci", &[]).await;
    repo.stage(&ada, &draft("work"), &[("src/a", "a")]).await;
    let request = StartRun {
        command: Command::new("make").unwrap(),
        prefix: None,
        add: std::collections::BTreeSet::new(),
        outputs: std::collections::BTreeSet::new(),
    };
    let runs = harness.assembly().runs();
    runs.start(&ada, repo.id, &draft("work"), request)
        .await
        .unwrap();
    let repositories = harness.repositories();

    repositories
        .delete_repository(&ada, &acme, &app_repository(), NOW)
        .await
        .unwrap();

    let claimed = harness.assembly().jobs().claim_run(&ci, NOW).await.unwrap();
    assert!(claimed.is_none());

    repositories
        .undelete_repository(&ada, &acme, &app_repository())
        .await
        .unwrap();

    let latest = runs.latest(&ada, repo.id, &draft("work")).await.unwrap();
    assert_eq!(latest.state, RunState::Cancelled);
}
