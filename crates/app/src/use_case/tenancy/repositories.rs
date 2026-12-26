//! The repositories driving port, served by the repository directory, the authorisation decision,
//! the membership and the directory changes it is given, and the delivery of a repository's outbox
//! entries once a change to it has committed (ADR 0044). Deletion leaves a tombstone (ADR 0072).

use std::sync::Arc;

use crate::domain::access::principal::Caller;
use crate::domain::tenancy::deletion::{Deletion, Retention};
use crate::domain::tenancy::name::{OrganisationName, RepositoryName};
use crate::domain::tenancy::repository::RepositoryId;
use crate::port::driven::access::authorisation_decision::{
    Action, AuthorisationDecision, Decision, Resource,
};
use crate::port::driven::access::membership::{Membership, Role};
use crate::port::driven::tenancy::directory_changes::{DirectoryChanges, OrganisationChange};
use crate::port::driven::tenancy::repository_directory::{DirectoryError, RepositoryDirectory};
use crate::port::driving::access::AccessError;
use crate::port::driving::tenancy::repositories::{Repositories, RepositoriesError};
use crate::use_case::access::administration::Administration;
use crate::use_case::access::{allowed, require};
use crate::use_case::tenancy::relay::Delivery;

/// The driven ports the repositories are built over.
pub struct RepositoriesAdapters {
    /// Keeps organisations and repositories.
    pub directory: Arc<dyn RepositoryDirectory>,
    /// Says what callers may do.
    pub authorisation: Arc<dyn AuthorisationDecision>,
    /// Keeps members and their grants.
    pub membership: Arc<dyn Membership>,
    /// Receives each organisation creation and deletion.
    pub changes: Arc<dyn DirectoryChanges>,
    /// Delivers the entries of a repository's change once it has committed.
    pub delivery: Arc<dyn Delivery>,
}

/// Organisations and repositories kept in the directory the composition site passes to it, for
/// the callers the authorisation decision allows, each organisation change reported to the
/// directory changes and each repository change followed by the delivery of its entries.
#[derive(Clone)]
pub struct RepositoriesService {
    directory: Arc<dyn RepositoryDirectory>,
    authorisation: Arc<dyn AuthorisationDecision>,
    membership: Arc<dyn Membership>,
    changes: Arc<dyn DirectoryChanges>,
    delivery: Arc<dyn Delivery>,
    administration: Administration,
    retention: Retention,
}

impl RepositoriesService {
    /// Repositories over `adapters`. Where `administration` is built-in, the creator of an
    /// organisation is made its admin in the membership; where it is external, no grant is
    /// written and an organisation missing from the directory is created on first use. What is
    /// deleted is due for purge after `retention`.
    pub fn new(
        adapters: RepositoriesAdapters,
        administration: Administration,
        retention: Retention,
    ) -> Self {
        let RepositoriesAdapters {
            directory,
            authorisation,
            membership,
            changes,
            delivery,
        } = adapters;
        Self {
            directory,
            authorisation,
            membership,
            changes,
            delivery,
            administration,
            retention,
        }
    }
}

impl RepositoriesService {
    /// Creates `organisation`, which the directory did not hold (`missing`), where `caller` may
    /// create it; otherwise returns `missing`. An organisation a concurrent creator made first
    /// counts as created and is not reported.
    async fn create_missing_organisation(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        missing: DirectoryError,
    ) -> Result<(), RepositoriesError> {
        let resource = Resource::Organisation(organisation.clone());
        let may_create = allowed(
            &*self.authorisation,
            caller.principal(),
            Action::CreateOrganisation,
            &resource,
        )
        .await
        .map_err(AccessError::from)?;
        if !may_create {
            return Err(missing.into());
        }
        match self.directory.create_organisation(organisation).await {
            Ok(()) => {
                self.changes
                    .organisation_changed(&OrganisationChange::Created(organisation.clone()))
                    .await;
                Ok(())
            }
            Err(DirectoryError::OrganisationExists(_)) => Ok(()),
            Err(error) => Err(self.refused(error)),
        }
    }

    /// `error` of a creation, with when the purge is due where something deleted holds the name.
    fn refused(&self, error: DirectoryError) -> RepositoriesError {
        match error {
            DirectoryError::OrganisationDeleted { deleted_at, .. }
            | DirectoryError::RepositoryDeleted { deleted_at, .. } => RepositoriesError::NameHeld {
                held: error,
                purge_at: self.retention.purge_at(deleted_at),
            },
            DirectoryError::OrganisationExists(_)
            | DirectoryError::OrganisationNotFound(_)
            | DirectoryError::RepositoryExists(..)
            | DirectoryError::RepositoryNotFound(..)
            | DirectoryError::Backend(_) => error.into(),
        }
    }

    /// Requires that `caller` may delete the repository `id`, answering as for a missing one
    /// where they may not read it either (ADR 0024).
    async fn require_delete_repository(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        id: RepositoryId,
    ) -> Result<(), RepositoriesError> {
        let resource = Resource::Repository {
            organisation: organisation.clone(),
            name: repository.clone(),
            repository: id,
        };
        let subject = caller.principal();
        let may = |action| allowed(&*self.authorisation, subject, action, &resource);
        if may(Action::DeleteRepository)
            .await
            .map_err(AccessError::from)?
        {
            return Ok(());
        }
        if may(Action::Read).await.map_err(AccessError::from)? {
            Err(AccessError::Denied(Action::DeleteRepository).into())
        } else {
            Err(AccessError::RepositoryNotFound(id).into())
        }
    }

    async fn require_delete_organisation(
        &self,
        caller: &Caller,
        name: &OrganisationName,
    ) -> Result<(), RepositoriesError> {
        require(
            &*self.authorisation,
            caller.principal(),
            Action::DeleteOrganisation,
            &Resource::Organisation(name.clone()),
        )
        .await?;
        Ok(())
    }

    async fn deliver_each(&self, repositories: Vec<RepositoryId>) {
        for repository in repositories {
            self.delivery.deliver(repository).await;
        }
    }
}

#[async_trait::async_trait]
impl Repositories for RepositoriesService {
    async fn create_organisation(
        &self,
        caller: &Caller,
        name: &OrganisationName,
    ) -> Result<(), RepositoriesError> {
        require(
            &*self.authorisation,
            caller.principal(),
            Action::CreateOrganisation,
            &Resource::Organisation(name.clone()),
        )
        .await?;
        self.directory
            .create_organisation(name)
            .await
            .map_err(|error| self.refused(error))?;
        self.changes
            .organisation_changed(&OrganisationChange::Created(name.clone()))
            .await;
        if self.administration == Administration::BuiltIn {
            self.membership
                .grant_role(name, caller.principal().id(), Role::Admin)
                .await?;
        }
        Ok(())
    }

    async fn create_repository(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, RepositoriesError> {
        require(
            &*self.authorisation,
            caller.principal(),
            Action::CreateRepository,
            &Resource::Organisation(organisation.clone()),
        )
        .await?;
        let id = match self
            .directory
            .create_repository(organisation, repository)
            .await
        {
            Err(missing @ DirectoryError::OrganisationNotFound(_))
                if self.administration == Administration::External =>
            {
                self.create_missing_organisation(caller, organisation, missing)
                    .await?;
                self.directory
                    .create_repository(organisation, repository)
                    .await
                    .map_err(|error| self.refused(error))?
            }
            created => created.map_err(|error| self.refused(error))?,
        };
        self.delivery.deliver(id).await;
        Ok(id)
    }

    async fn find_repository(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, RepositoriesError> {
        let id = self
            .directory
            .find_repository(organisation, repository)
            .await?;
        let resource = Resource::Repository {
            organisation: organisation.clone(),
            name: repository.clone(),
            repository: id,
        };
        match self
            .authorisation
            .decide(caller.principal(), Action::Read, &resource)
            .await
            .map_err(AccessError::from)?
        {
            Decision::Allow => Ok(id),
            Decision::Deny => Err(DirectoryError::RepositoryNotFound(
                organisation.clone(),
                repository.clone(),
            )
            .into()),
        }
    }

    async fn delete_repository(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        now: i64,
    ) -> Result<i64, RepositoriesError> {
        let id = self
            .directory
            .find_repository(organisation, repository)
            .await?;
        self.require_delete_repository(caller, organisation, repository, id)
            .await?;
        let deletion = Deletion {
            at: now,
            by: caller.principal().id(),
            actor: caller.actor().cloned(),
        };
        let id = self
            .directory
            .delete_repository(organisation, repository, &deletion)
            .await?;
        self.delivery.deliver(id).await;
        Ok(self.retention.purge_at(now))
    }

    async fn undelete_repository(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryId, RepositoriesError> {
        let id = self
            .directory
            .find_deleted_repository(organisation, repository)
            .await?;
        self.require_delete_repository(caller, organisation, repository, id)
            .await?;
        let id = self
            .directory
            .undelete_repository(organisation, repository)
            .await?;
        self.delivery.deliver(id).await;
        Ok(id)
    }

    async fn delete_organisation(
        &self,
        caller: &Caller,
        name: &OrganisationName,
        now: i64,
    ) -> Result<i64, RepositoriesError> {
        self.require_delete_organisation(caller, name).await?;
        let deletion = Deletion {
            at: now,
            by: caller.principal().id(),
            actor: caller.actor().cloned(),
        };
        let deleted = self.directory.delete_organisation(name, &deletion).await?;
        // The repositories' deletions are reported before the organisation's (ADR 0067).
        self.deliver_each(deleted).await;
        self.changes
            .organisation_changed(&OrganisationChange::Deleted(name.clone()))
            .await;
        Ok(self.retention.purge_at(now))
    }

    async fn undelete_organisation(
        &self,
        caller: &Caller,
        name: &OrganisationName,
    ) -> Result<(), RepositoriesError> {
        self.require_delete_organisation(caller, name).await?;
        let restored = self.directory.undelete_organisation(name).await?;
        self.changes
            .organisation_changed(&OrganisationChange::Created(name.clone()))
            .await;
        self.deliver_each(restored).await;
        Ok(())
    }
}
