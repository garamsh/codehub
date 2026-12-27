//! Who administers members, an organisation created on first use, and the directory changes
//! reported, through the driving ports.

#[cfg(test)]
pub mod common;

use std::sync::{Arc, Mutex};

use adapter_memory::{MemoryRepositoryDirectory, ReceivedChange};
use app::domain::organisation::deletion::{Deletion, Retention};
use app::domain::organisation::description::Description;
use app::domain::organisation::listing::{Limit, PageRequest};
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::organisation::principal::{Caller, ChangedBy, PrincipalId};
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::path::{Path, Prefix};
use app::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, AuthorisationError, Decision, Resource,
};
use app::port::driven::organisation::directory_changes::{
    ChangeKind, OrganisationChange, RepositoryChange,
};
use app::port::driven::organisation::directory_outbox::DirectoryOutbox;
use app::port::driven::organisation::membership::{Access, Role};
use app::port::driven::organisation::repository_directory::{
    DirectoryError, RepositoryDirectory, RepositoryEntry,
};
use app::port::driving::organisation::AccessError;
use app::port::driving::organisation::members::{Members, MembersError};
use app::port::driving::organisation::repositories::{Repositories, RepositoriesError};
use app::port::driving::workspaces::source_control::SourceControl;
use app::use_case::organisation::administration::Administration;
use app::use_case::organisation::members::{MembersAdapters, MembersService};
use app::use_case::organisation::repositories::{RepositoriesAdapters, RepositoriesService};
use app::use_case::workspaces::source_control::{SourceControlAdapters, SourceControlService};
use common::Harness;
use test_support::contract::{Deployment, MAX_UPLOAD_SIZE};

/// The first page of a listing.
#[cfg(test)]
fn first_page<N>() -> PageRequest<N> {
    PageRequest {
        after: None,
        limit: Limit::default(),
    }
}

#[cfg(test)]
fn organisation(name: &str) -> OrganisationName {
    name.parse().unwrap()
}

#[cfg(test)]
fn app_repository() -> RepositoryName {
    "app".parse().unwrap()
}

#[cfg(test)]
fn organisation_created(name: &str) -> ReceivedChange {
    ReceivedChange::Organisation(OrganisationChange::Created(organisation(name)))
}

/// The entry that reports the creation of `app` in `organisation` as repository `id`.
#[cfg(test)]
fn app_created(organisation: &str, id: RepositoryId) -> RepositoryChange {
    RepositoryChange {
        organisation: self::organisation(organisation),
        name: app_repository(),
        repository: id,
        kind: ChangeKind::Created,
        sequence: 1,
    }
}

/// The entries the outbox holds for the one repository it has any for; the harness delivers
/// nothing, so a creation's entry stays.
#[cfg(test)]
async fn pending(harness: &Harness) -> Vec<RepositoryChange> {
    harness.outbox.claim(None, 0, 0).await.unwrap()
}

/// Whether `caller` may create repositories in `organisation`, as the harness decides it.
#[cfg(test)]
async fn may_create_repositories(harness: &Harness, caller: &Caller, name: &str) -> Decision {
    harness
        .authorisation
        .decide(
            caller,
            Action::CreateRepository,
            &Resource::Organisation(organisation(name)),
        )
        .await
        .unwrap()
}

/// A decision point that cannot be reached.
#[cfg(test)]
struct Unreachable;

#[cfg(test)]
#[async_trait::async_trait]
impl AuthorisationDecision for Unreachable {
    async fn decide(
        &self,
        _subject: &Caller,
        _action: Action,
        _resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        Err(AuthorisationError::Backend("unreachable".to_owned()))
    }
}

/// A decision point that allows everything and keeps the resources it was asked about.
#[cfg(test)]
#[derive(Default)]
struct Recording {
    resources: Mutex<Vec<Resource>>,
}

#[cfg(test)]
impl Recording {
    fn record(&self, resource: &Resource) {
        self.resources.lock().unwrap().push(resource.clone());
    }
}

#[cfg(test)]
#[async_trait::async_trait]
impl AuthorisationDecision for Recording {
    async fn decide(
        &self,
        _subject: &Caller,
        _action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        self.record(resource);
        Ok(Decision::Allow)
    }
}

/// A directory in which another creator makes each organisation just before this one does.
#[cfg(test)]
#[derive(Default)]
struct Racing {
    inner: MemoryRepositoryDirectory,
}

#[cfg(test)]
#[async_trait::async_trait]
impl RepositoryDirectory for Racing {
    async fn create_organisation(
        &self,
        name: &OrganisationName,
        by: &ChangedBy,
    ) -> Result<(), DirectoryError> {
        self.inner.create_organisation(name, by).await?;
        Err(DirectoryError::OrganisationExists(name.clone()))
    }

    async fn create_described_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        description: &Description,
    ) -> Result<RepositoryId, DirectoryError> {
        self.inner
            .create_described_repository(organisation, repository, description)
            .await
    }

    async fn describe_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        description: &Description,
    ) -> Result<RepositoryId, DirectoryError> {
        self.inner
            .describe_repository(organisation, repository, description)
            .await
    }

    async fn create_hidden_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError> {
        self.inner
            .create_hidden_repository(organisation, repository)
            .await
    }

    async fn record_import_progress(&self, repository: RepositoryId) -> Result<(), DirectoryError> {
        self.inner.record_import_progress(repository).await
    }

    async fn reveal_repository(&self, repository: RepositoryId) -> Result<(), DirectoryError> {
        self.inner.reveal_repository(repository).await
    }

    async fn find_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError> {
        self.inner.find_repository(organisation, repository).await
    }

    async fn repositories_of(
        &self,
        organisation: &OrganisationName,
    ) -> Result<Vec<(RepositoryName, RepositoryId)>, DirectoryError> {
        self.inner.repositories_of(organisation).await
    }

    async fn repository_entry(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryEntry, DirectoryError> {
        self.inner.repository_entry(organisation, repository).await
    }

    async fn repository_entries(
        &self,
        organisation: &OrganisationName,
        after: Option<&RepositoryName>,
        count: usize,
    ) -> Result<Vec<RepositoryEntry>, DirectoryError> {
        self.inner
            .repository_entries(organisation, after, count)
            .await
    }

    async fn organisations(
        &self,
        after: Option<&OrganisationName>,
        count: usize,
    ) -> Result<Vec<OrganisationName>, DirectoryError> {
        self.inner.organisations(after, count).await
    }

    async fn live_organisations(
        &self,
        names: &[OrganisationName],
    ) -> Result<Vec<OrganisationName>, DirectoryError> {
        self.inner.live_organisations(names).await
    }

    async fn names_of(
        &self,
        repository: RepositoryId,
    ) -> Result<Option<(OrganisationName, RepositoryName)>, DirectoryError> {
        self.inner.names_of(repository).await
    }

    async fn find_deleted_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, DirectoryError> {
        self.inner
            .find_deleted_repository(organisation, repository)
            .await
    }

    async fn delete_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        deletion: &Deletion,
    ) -> Result<RepositoryId, DirectoryError> {
        self.inner
            .delete_repository(organisation, repository, deletion)
            .await
    }

    async fn undelete_repository(
        &self,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        by: &ChangedBy,
    ) -> Result<RepositoryId, DirectoryError> {
        self.inner
            .undelete_repository(organisation, repository, by)
            .await
    }

    async fn delete_organisation(
        &self,
        name: &OrganisationName,
        deletion: &Deletion,
    ) -> Result<Vec<RepositoryId>, DirectoryError> {
        self.inner.delete_organisation(name, deletion).await
    }

    async fn undelete_organisation(
        &self,
        name: &OrganisationName,
        by: &ChangedBy,
    ) -> Result<Vec<RepositoryId>, DirectoryError> {
        self.inner.undelete_organisation(name, by).await
    }
}

/// Every members operation, as `caller` asking for `member`, over `authorisation`.
#[cfg(test)]
async fn every_members_operation(
    harness: &Harness,
    authorisation: Arc<dyn AuthorisationDecision>,
    administration: Administration,
    caller: &Caller,
    member: PrincipalId,
) -> Vec<Result<(), MembersError>> {
    let members = MembersService::new(
        MembersAdapters {
            directory: harness.directory.clone(),
            authorisation,
            membership: harness.membership.clone(),
            principals: harness.principals.clone(),
        },
        administration,
    );
    let (acme, app) = (organisation("acme"), app_repository());
    vec![
        members.add_member(caller, &acme, member, Role::Admin).await,
        members.remove_member(caller, &acme, member).await,
        members
            .add_grant(caller, &acme, member, &app, Prefix::whole(), Access::Read)
            .await,
        members
            .remove_grant(caller, &acme, member, &app, Prefix::whole(), Access::Read)
            .await,
        members.members(caller, &acme, first_page()).await.map(drop),
        members.teams(caller, &acme, first_page()).await.map(drop),
        members
            .grants(caller, &acme, &app, first_page())
            .await
            .map(drop),
    ]
}

#[tokio::test]
async fn refuses_every_members_operation_in_external_mode_before_asking_the_decision() {
    let harness = Harness::default();
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let operation = |administration| {
        every_members_operation(
            &harness,
            Arc::new(Unreachable),
            administration,
            &ada,
            bob.principal().id(),
        )
    };

    assert_eq!(
        operation(Administration::External).await,
        vec![Err(MembersError::ExternallyAdministered); 7]
    );
    // The same calls in built-in mode reach the decision, which is what fails them.
    let unreachable = MembersError::Access(AccessError::Authorisation(
        AuthorisationError::Backend("unreachable".to_owned()),
    ));
    assert_eq!(
        operation(Administration::BuiltIn).await,
        vec![Err(unreachable); 7]
    );
}

#[tokio::test]
async fn writes_no_member_when_refusing_a_members_operation_in_external_mode() {
    let harness = Harness::default();
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    let bob = harness.caller("bob").await;

    let refused = every_members_operation(
        &harness,
        harness.authorisation.clone(),
        Administration::External,
        &ada,
        bob.principal().id(),
    )
    .await;

    assert_eq!(refused, vec![Err(MembersError::ExternallyAdministered); 7]);
    assert_eq!(
        may_create_repositories(&harness, &bob, "acme").await,
        Decision::Deny
    );
    // The same admin adding bob in built-in mode does write him, so the Deny above is the
    // refusal's.
    MembersService::new(
        MembersAdapters {
            directory: harness.directory.clone(),
            authorisation: harness.authorisation.clone(),
            membership: harness.membership.clone(),
            principals: harness.principals.clone(),
        },
        Administration::BuiltIn,
    )
    .add_member(
        &ada,
        &organisation("acme"),
        bob.principal().id(),
        Role::Admin,
    )
    .await
    .unwrap();
    assert_eq!(
        may_create_repositories(&harness, &bob, "acme").await,
        Decision::Allow
    );
}

#[tokio::test]
async fn creates_an_organisation_in_external_mode_without_an_admin_grant_and_reports_it_once() {
    let harness = Harness::default();
    let ada = harness.caller("ada").await;

    harness
        .administered(Administration::External)
        .create_organisation(&ada, &organisation("acme"))
        .await
        .unwrap();

    assert_eq!(
        harness.changes.reported(),
        vec![organisation_created("acme")]
    );
    assert_eq!(
        may_create_repositories(&harness, &ada, "acme").await,
        Decision::Deny
    );
    // Built-in mode makes the creator an admin, so the Deny above is the mode's.
    harness
        .administered(Administration::BuiltIn)
        .create_organisation(&ada, &organisation("beta"))
        .await
        .unwrap();
    assert_eq!(
        may_create_repositories(&harness, &ada, "beta").await,
        Decision::Allow
    );
}

#[tokio::test]
async fn creates_a_missing_organisation_on_first_use_where_the_decision_allows_it() {
    let harness = Harness::default();
    let ada = harness.caller("ada").await;
    harness
        .authorisation
        .answer(Action::CreateRepository, Decision::Allow);
    harness
        .authorisation
        .answer(Action::CreateOrganisation, Decision::Allow);

    let id = harness
        .administered(Administration::External)
        .create_repository(&ada, &organisation("acme"), &app_repository())
        .await
        .unwrap();

    assert_eq!(
        harness
            .directory
            .find_repository(&organisation("acme"), &app_repository())
            .await,
        Ok(id)
    );
    assert_eq!(
        harness.changes.reported(),
        vec![organisation_created("acme")]
    );
    assert_eq!(pending(&harness).await, vec![app_created("acme", id)]);
}

#[tokio::test]
async fn does_not_create_a_missing_organisation_where_the_decision_denies_it() {
    let harness = Harness::default();
    let ada = harness.caller("ada").await;
    harness
        .authorisation
        .answer(Action::CreateRepository, Decision::Allow);
    harness
        .authorisation
        .answer(Action::CreateOrganisation, Decision::Deny);
    let repositories = harness.administered(Administration::External);

    assert_eq!(
        repositories
            .create_repository(&ada, &organisation("acme"), &app_repository())
            .await,
        Err(RepositoriesError::Directory(
            DirectoryError::OrganisationNotFound(organisation("acme"))
        ))
    );

    assert_eq!(
        harness
            .directory
            .create_repository(&organisation("acme"), &app_repository())
            .await,
        Err(DirectoryError::OrganisationNotFound(organisation("acme")))
    );
    assert_eq!(harness.changes.reported(), vec![]);
    assert_eq!(pending(&harness).await, vec![]);
    // Allowing the creation is all that differs, so the refusal was the decision's.
    harness
        .authorisation
        .answer(Action::CreateOrganisation, Decision::Allow);
    let id = repositories
        .create_repository(&ada, &organisation("acme"), &app_repository())
        .await
        .unwrap();
    assert_eq!(
        harness.changes.reported(),
        vec![organisation_created("acme")]
    );
    assert_eq!(pending(&harness).await, vec![app_created("acme", id)]);
}

#[tokio::test]
async fn counts_an_organisation_a_concurrent_creator_made_as_created_and_does_not_report_it() {
    let harness = Harness::default();
    let ada = harness.caller("ada").await;
    harness
        .authorisation
        .answer(Action::CreateRepository, Decision::Allow);
    let directory = Arc::new(Racing::default());
    let repositories = RepositoriesService::new(
        RepositoriesAdapters {
            directory: directory.clone(),
            authorisation: harness.authorisation.clone(),
            membership: harness.membership.clone(),
            changes: harness.changes.clone(),
            delivery: harness.delivery.clone(),
        },
        Administration::External,
        Retention::default(),
    );

    let id = repositories
        .create_repository(&ada, &organisation("acme"), &app_repository())
        .await
        .unwrap();

    assert_eq!(
        directory
            .find_repository(&organisation("acme"), &app_repository())
            .await,
        Ok(id)
    );
    assert_eq!(harness.changes.reported(), vec![]);
    assert_eq!(pending(&harness).await, vec![]);
}

#[tokio::test]
async fn does_not_create_a_missing_organisation_in_built_in_mode() {
    let harness = Harness::default();
    let ada = harness.caller("ada").await;
    harness
        .authorisation
        .answer(Action::CreateRepository, Decision::Allow);

    assert_eq!(
        harness
            .repositories()
            .create_repository(&ada, &organisation("acme"), &app_repository())
            .await,
        Err(RepositoriesError::Directory(
            DirectoryError::OrganisationNotFound(organisation("acme"))
        ))
    );

    assert_eq!(
        harness
            .directory
            .create_repository(&organisation("acme"), &app_repository())
            .await,
        Err(DirectoryError::OrganisationNotFound(organisation("acme")))
    );
    assert_eq!(harness.changes.reported(), vec![]);
}

#[tokio::test]
async fn reports_nothing_for_a_creation_that_fails() {
    let harness = Harness::default();
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let id = harness.repository(&ada, "acme").await.id;
    let reported = vec![organisation_created("acme")];
    let entries = vec![app_created("acme", id)];
    assert_eq!(harness.changes.reported(), reported);
    assert_eq!(pending(&harness).await, entries);
    let repositories = harness.repositories();

    assert_eq!(
        repositories
            .create_organisation(&ada, &organisation("acme"))
            .await,
        Err(RepositoriesError::Directory(
            DirectoryError::OrganisationExists(organisation("acme"))
        ))
    );
    assert_eq!(
        repositories
            .create_repository(&ada, &organisation("acme"), &app_repository())
            .await,
        Err(RepositoriesError::Directory(
            DirectoryError::RepositoryExists(organisation("acme"), app_repository())
        ))
    );
    assert_eq!(
        repositories
            .create_repository(&bob, &organisation("acme"), &"other".parse().unwrap())
            .await,
        Err(RepositoriesError::Access(AccessError::Denied(
            Action::CreateRepository
        )))
    );

    assert_eq!(harness.changes.reported(), reported);
    assert_eq!(pending(&harness).await, entries);
}

#[tokio::test]
async fn reports_a_repository_created_in_built_in_mode_and_makes_its_creator_admin() {
    let harness = Harness::default();
    let ada = harness.caller("ada").await;

    let id = harness.repository(&ada, "acme").await.id;

    assert_eq!(
        harness.changes.reported(),
        vec![organisation_created("acme")]
    );
    assert_eq!(pending(&harness).await, vec![app_created("acme", id)]);
    assert_eq!(
        may_create_repositories(&harness, &ada, "acme").await,
        Decision::Allow
    );
}

#[tokio::test]
async fn creates_nothing_when_finding_a_repository_of_a_missing_organisation_in_external_mode() {
    let harness = Harness::default();
    let ada = harness.caller("ada").await;
    harness.authorisation.answer(Action::Read, Decision::Allow);
    harness
        .authorisation
        .answer(Action::CreateOrganisation, Decision::Allow);
    harness
        .authorisation
        .answer(Action::CreateRepository, Decision::Allow);

    assert_eq!(
        harness
            .administered(Administration::External)
            .find_repository(&ada, &organisation("acme"), &app_repository())
            .await,
        Err(RepositoriesError::Directory(
            DirectoryError::RepositoryNotFound(organisation("acme"), app_repository())
        ))
    );

    assert_eq!(
        harness
            .directory
            .create_repository(&organisation("acme"), &app_repository())
            .await,
        Err(DirectoryError::OrganisationNotFound(organisation("acme")))
    );
    assert_eq!(harness.changes.reported(), vec![]);
}

#[tokio::test]
async fn names_the_repository_in_each_resource_it_asks_the_decision_about() {
    let harness = Harness::default();
    let ada = harness.caller("ada").await;
    let id = harness.repository(&ada, "acme").await.id;
    let recording = Arc::new(Recording::default());
    let path: Path = "src/a.txt".parse().unwrap();

    RepositoriesService::new(
        RepositoriesAdapters {
            directory: harness.directory.clone(),
            authorisation: recording.clone(),
            membership: harness.membership.clone(),
            changes: harness.changes.clone(),
            delivery: harness.delivery.clone(),
        },
        Administration::BuiltIn,
        Retention::default(),
    )
    .find_repository(&ada, &organisation("acme"), &app_repository())
    .await
    .unwrap();
    // Whether the read succeeds is not the point; the decision has been asked by then.
    drop(
        SourceControlService::new(
            SourceControlAdapters {
                objects: harness.objects.clone(),
                incoming: harness.objects.clone(),
                holds: harness.holds.clone(),
                log: harness.log.clone(),
                derived: harness.derived.clone(),
                commits: harness.commits.clone(),
                landings: harness.landings(),
                drafts: harness.drafts.clone(),
                cache_refs: harness.cache_refs.clone(),
                queue: harness.queue.clone(),
                releases: harness.releases.clone(),
                directory: harness.directory.clone(),
                authorisation: recording.clone(),
                definitions: harness.definitions.clone(),
            },
            MAX_UPLOAD_SIZE,
        )
        .read_file(&ada, id, None, &path)
        .await,
    );

    let repository = |organisation: &str| Resource::Repository {
        organisation: self::organisation(organisation),
        name: app_repository(),
        repository: id,
    };
    assert_eq!(
        *recording.resources.lock().unwrap(),
        vec![
            repository("acme"),
            repository("acme"),
            Resource::Path {
                organisation: organisation("acme"),
                name: app_repository(),
                repository: id,
                path,
            },
        ]
    );
}

#[tokio::test]
async fn answers_the_names_of_a_repository_from_its_identifier() {
    let harness = Harness::default();
    let ada = harness.caller("ada").await;
    let id = harness.repository(&ada, "acme").await.id;

    assert_eq!(
        harness.directory.names_of(id).await,
        Ok(Some((organisation("acme"), app_repository())))
    );
    assert_eq!(
        harness
            .directory
            .names_of(RepositoryId::new(id.value() + 1))
            .await,
        Ok(None)
    );
}
