//! The repository list, served by the organisation system's repositories, which decide what the
//! caller may read, and the changeset log, which says where each one's `main` points.

use std::sync::Arc;

use crate::domain::organisation::listing::{Page, PageRequest};
use crate::domain::organisation::name::{OrganisationName, RepositoryName};
use crate::domain::organisation::principal::Caller;
use crate::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use crate::port::driving::workspaces::repository_list::{
    ListedRepository, RepositoryList, RepositoryListError,
};
use crate::use_case::organisation::repositories::RepositoriesService;

/// The repository list over the repositories and the log the composition site passes to it.
pub struct RepositoryListService {
    repositories: RepositoriesService,
    log: Arc<dyn ChangesetLog>,
}

impl RepositoryListService {
    /// The list of what `repositories` lets a caller read, with the `main` `log` holds of each.
    #[must_use]
    pub fn new(repositories: RepositoriesService, log: Arc<dyn ChangesetLog>) -> Self {
        Self { repositories, log }
    }
}

#[async_trait::async_trait]
impl RepositoryList for RepositoryListService {
    async fn repositories(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        request: &PageRequest<RepositoryName>,
    ) -> Result<Page<ListedRepository, RepositoryName>, RepositoryListError> {
        let page = self
            .repositories
            .readable_repositories(caller, organisation, request)
            .await?;
        let mut entries = Vec::with_capacity(page.entries.len());
        for repository in page.entries {
            let main = self.log.read_ref(repository.id, Ref::Main).await?;
            entries.push(ListedRepository { repository, main });
        }
        Ok(Page {
            entries,
            next: page.next,
        })
    }
}
