//! The repositories driving port, served by the repository directory, the authorisation decision,
//! the membership and the directory changes it is given, and the delivery of a repository's outbox
//! entries once a change to it has committed (ADR 0044). Deletion leaves a tombstone (ADR 0072).

use std::sync::Arc;

use crate::domain::organisation::deletion::{Deletion, Retention};
use crate::domain::organisation::description::Description;
use crate::domain::organisation::listing::{Page, PageRequest};
use crate::domain::organisation::name::{OrganisationName, RepositoryName};
use crate::domain::organisation::principal::{Caller, ChangedBy};
use crate::domain::organisation::repository::RepositoryId;
use crate::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, Decision, Resource,
};
use crate::port::driven::organisation::directory_changes::{DirectoryChanges, OrganisationChange};
use crate::port::driven::organisation::membership::{Membership, Role};
use crate::port::driven::organisation::repository_directory::{
    DirectoryError, RepositoryDirectory, RepositoryEntry,
};
use crate::port::driving::organisation::AccessError;
use crate::port::driving::organisation::repositories::{
    Repositories, RepositoriesError, RepositoryOverview,
};
use crate::use_case::organisation::administration::Administration;
use crate::use_case::organisation::relay::Delivery;
use crate::use_case::organisation::{allowed, decide, decide_all, require};

/// The names a listing reads and has decided at a time, whatever the page's limit, so the number
/// of decision calls does not grow as the page asked for shrinks.
const LISTING_WINDOW: usize = 100;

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
            caller,
            Action::CreateOrganisation,
            &resource,
        )
        .await
        .map_err(AccessError::from)?;
        if !may_create {
            return Err(missing.into());
        }
        match self
            .directory
            .create_organisation(organisation, &self.changed_by(caller))
            .await
        {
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
            | DirectoryError::NotAnAdministrator
            | DirectoryError::Backend(_) => error.into(),
        }
    }

    /// `caller` as who changes the directory: as an administrator where members are kept here.
    fn changed_by(&self, caller: &Caller) -> ChangedBy {
        let by = ChangedBy::from(caller);
        match self.administration {
            Administration::BuiltIn => by,
            Administration::External => by.allowed_elsewhere(),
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
        let subject = caller;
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
            Err(DirectoryError::RepositoryNotFound(organisation.clone(), repository.clone()).into())
        }
    }

    /// The repository `changed` deleted or restored. Where `caller` stopped being an administrator
    /// while the change waited, it is answered as if it had asked after that.
    async fn unless_administrator_no_longer(
        &self,
        changed: Result<RepositoryId, DirectoryError>,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        id: RepositoryId,
    ) -> Result<RepositoryId, RepositoriesError> {
        if changed == Err(DirectoryError::NotAnAdministrator) {
            self.require_delete_repository(caller, organisation, repository, id)
                .await?;
            return Err(AccessError::Denied(Action::DeleteRepository).into());
        }
        Ok(changed?)
    }

    async fn require_delete_organisation(
        &self,
        caller: &Caller,
        name: &OrganisationName,
    ) -> Result<(), RepositoriesError> {
        require(
            &*self.authorisation,
            caller,
            Action::DeleteOrganisation,
            &Resource::Organisation(name.clone()),
        )
        .await?;
        Ok(())
    }

    /// The repository of `entry` in `organisation` as the screens show it, where `caller` may
    /// read it, and the missing repository's error otherwise.
    async fn overview(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        entry: RepositoryEntry,
    ) -> Result<RepositoryOverview, RepositoriesError> {
        let resource = Resource::Repository {
            organisation: organisation.clone(),
            name: entry.name.clone(),
            repository: entry.id,
        };
        match decide(&*self.authorisation, caller, Action::Read, &resource)
            .await
            .map_err(AccessError::from)?
        {
            Decision::Allow => self.with_its_publicity(entry).await,
            Decision::Deny => {
                Err(DirectoryError::RepositoryNotFound(organisation.clone(), entry.name).into())
            }
        }
    }

    /// `entries` with whether each is public, which only codehub's own members say.
    async fn with_publicity(
        &self,
        entries: Vec<RepositoryEntry>,
    ) -> Result<Vec<RepositoryOverview>, RepositoriesError> {
        let public: Vec<Option<bool>> = match self.administration {
            Administration::BuiltIn => {
                let ids: Vec<RepositoryId> = entries.iter().map(|entry| entry.id).collect();
                let public = self.membership.public_among(&ids).await?;
                public.into_iter().map(Some).collect()
            }
            Administration::External => vec![None; entries.len()],
        };
        Ok(entries
            .into_iter()
            .zip(public)
            .map(|(entry, public)| RepositoryOverview {
                name: entry.name,
                id: entry.id,
                description: entry.description,
                public,
            })
            .collect())
    }

    /// `entry` with whether it is public.
    async fn with_its_publicity(
        &self,
        entry: RepositoryEntry,
    ) -> Result<RepositoryOverview, RepositoriesError> {
        let not_found = DirectoryError::Backend(format!(
            "membership said nothing of repository {}",
            entry.id
        ));
        self.with_publicity(vec![entry])
            .await?
            .pop()
            .ok_or_else(|| not_found.into())
    }

    /// A page of the repositories of `organisation` that `caller` may read, in name order, and
    /// none of an organisation that does not exist. The directory is read [`LISTING_WINDOW`] at a
    /// time, each window decided in one call, until one more than the limit is readable or the
    /// directory has no more; a window that fails fails the listing. So the page and its `next` depend only on the
    /// repositories `caller` may read, and nothing tells that one was left out (ADR 0064).
    ///
    /// # Errors
    ///
    /// [`RepositoriesError::Access`] where the decision could not be made, and
    /// [`RepositoriesError::Directory`] or [`RepositoriesError::Membership`] where a store failed.
    pub async fn readable_repositories(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        request: &PageRequest<RepositoryName>,
    ) -> Result<Page<RepositoryOverview, RepositoryName>, RepositoriesError> {
        let wanted = request.limit.get() + 1;
        let mut readable = Vec::with_capacity(wanted);
        let mut after = request.after.clone();
        loop {
            let window = self
                .directory
                .repository_entries(organisation, after.as_ref(), LISTING_WINDOW)
                .await?;
            let exhausted = window.len() < LISTING_WINDOW;
            after = window.last().map(|entry| entry.name.clone());
            let resources: Vec<Resource> = window
                .iter()
                .map(|entry| Resource::Repository {
                    organisation: organisation.clone(),
                    name: entry.name.clone(),
                    repository: entry.id,
                })
                .collect();
            let decisions = decide_all(&*self.authorisation, caller, Action::Read, &resources)
                .await
                .map_err(AccessError::from)?;
            readable.extend(
                window
                    .into_iter()
                    .zip(decisions)
                    .filter(|(_, decision)| *decision == Decision::Allow)
                    .map(|(entry, _)| entry),
            );
            if exhausted || readable.len() >= wanted {
                break;
            }
        }
        readable.truncate(wanted);
        let page = Page::of(readable, request.limit, |entry| entry.name.clone());
        Ok(Page {
            entries: self.with_publicity(page.entries).await?,
            next: page.next,
        })
    }

    /// One window of at most `count` organisations after `after` that may hold one `caller` sees,
    /// and those of them it sees.
    async fn organisation_window(
        &self,
        caller: &Caller,
        after: Option<&OrganisationName>,
        count: usize,
    ) -> Result<(Vec<OrganisationName>, Vec<OrganisationName>), RepositoriesError> {
        match self.administration {
            Administration::BuiltIn => {
                let window = self
                    .membership
                    .organisations_of(caller.principal().id(), after, count)
                    .await?;
                let live = self.directory.live_organisations(&window).await?;
                Ok((window, live))
            }
            Administration::External => {
                let window = self.directory.organisations(after, count).await?;
                let resources: Vec<Resource> =
                    window.iter().cloned().map(Resource::Organisation).collect();
                let decisions = decide_all(
                    &*self.authorisation,
                    caller,
                    Action::CreateOrganisation,
                    &resources,
                )
                .await
                .map_err(AccessError::from)?;
                let used = window
                    .iter()
                    .zip(decisions)
                    .filter(|(_, decision)| *decision == Decision::Allow)
                    .map(|(name, _)| name.clone())
                    .collect();
                Ok((window, used))
            }
        }
    }

    async fn deliver_each(&self, repositories: Vec<RepositoryId>) {
        for repository in repositories {
            self.delivery.deliver(repository).await;
        }
    }
}

/// `error` of an organisation's deletion or its undoing, as the caller is answered.
fn organisation_refused(error: DirectoryError) -> RepositoriesError {
    if error == DirectoryError::NotAnAdministrator {
        AccessError::Denied(Action::DeleteOrganisation).into()
    } else {
        error.into()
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
            caller,
            Action::CreateOrganisation,
            &Resource::Organisation(name.clone()),
        )
        .await?;
        self.directory
            .create_organisation(name, &self.changed_by(caller))
            .await
            .map_err(|error| self.refused(error))?;
        self.changes
            .organisation_changed(&OrganisationChange::Created(name.clone()))
            .await;
        if self.administration == Administration::BuiltIn {
            self.membership
                .grant_role(
                    name,
                    caller.principal().id(),
                    Role::Admin,
                    &ChangedBy::from(caller).allowed_elsewhere(),
                )
                .await?;
        }
        Ok(())
    }

    async fn create_described_repository(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        description: &Description,
    ) -> Result<RepositoryId, RepositoriesError> {
        require(
            &*self.authorisation,
            caller,
            Action::CreateRepository,
            &Resource::Organisation(organisation.clone()),
        )
        .await?;
        let id = match self
            .directory
            .create_described_repository(organisation, repository, description)
            .await
        {
            Err(missing @ DirectoryError::OrganisationNotFound(_))
                if self.administration == Administration::External =>
            {
                self.create_missing_organisation(caller, organisation, missing)
                    .await?;
                self.directory
                    .create_described_repository(organisation, repository, description)
                    .await
                    .map_err(|error| self.refused(error))?
            }
            created => created.map_err(|error| self.refused(error))?,
        };
        self.delivery.deliver(id).await;
        Ok(id)
    }

    async fn repository(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: &RepositoryName,
    ) -> Result<RepositoryOverview, RepositoriesError> {
        let entry = self
            .directory
            .repository_entry(organisation, repository)
            .await?;
        self.overview(caller, organisation, entry).await
    }

    async fn describe_repository(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        repository: &RepositoryName,
        description: &Description,
    ) -> Result<RepositoryOverview, RepositoriesError> {
        let id = self
            .directory
            .find_repository(organisation, repository)
            .await?;
        self.require_delete_repository(caller, organisation, repository, id)
            .await?;
        self.directory
            .describe_repository(organisation, repository, description)
            .await?;
        let entry = self
            .directory
            .repository_entry(organisation, repository)
            .await?;
        self.with_its_publicity(entry).await
    }

    async fn organisations(
        &self,
        caller: &Caller,
        request: &PageRequest<OrganisationName>,
    ) -> Result<Page<OrganisationName, OrganisationName>, RepositoriesError> {
        let wanted = request.limit.get() + 1;
        let mut seen = Vec::with_capacity(wanted);
        let mut after = request.after.clone();
        loop {
            let (window, kept) = self
                .organisation_window(caller, after.as_ref(), LISTING_WINDOW)
                .await?;
            let exhausted = window.len() < LISTING_WINDOW;
            after = window.last().cloned();
            seen.extend(kept);
            if exhausted || seen.len() >= wanted {
                break;
            }
        }
        seen.truncate(wanted);
        Ok(Page::of(seen, request.limit, Clone::clone))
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
        match decide(&*self.authorisation, caller, Action::Read, &resource)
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
            by: self.changed_by(caller),
        };
        let changed = self
            .directory
            .delete_repository(organisation, repository, &deletion)
            .await;
        let id = self
            .unless_administrator_no_longer(changed, caller, organisation, repository, id)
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
        let changed = self
            .directory
            .undelete_repository(organisation, repository, &self.changed_by(caller))
            .await;
        let id = self
            .unless_administrator_no_longer(changed, caller, organisation, repository, id)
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
            by: self.changed_by(caller),
        };
        let deleted = self
            .directory
            .delete_organisation(name, &deletion)
            .await
            .map_err(organisation_refused)?;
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
        let restored = self
            .directory
            .undelete_organisation(name, &self.changed_by(caller))
            .await
            .map_err(organisation_refused)?;
        self.changes
            .organisation_changed(&OrganisationChange::Created(name.clone()))
            .await;
        self.deliver_each(restored).await;
        Ok(())
    }
}
