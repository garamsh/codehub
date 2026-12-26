//! Closing a workspace: what a landing, a discard and an expiry each end with (ADR 0075).

use std::fmt;

use crate::domain::organisation::repository::RepositoryId;
use crate::domain::workspaces::draft::{DraftId, Instance};
use crate::port::driven::checks::cache_refs::{CacheRefs, CacheRefsError};
use crate::port::driven::workspaces::draft_store::{DraftStore, DraftStoreError};
use crate::use_case::checks::cache_refs::remove_workspace_cache_refs;

/// Why a workspace was not closed whole.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum CloseError {
    /// The draft was not removed, and the workspace stays open.
    Drafts(DraftStoreError),
    /// The draft was removed and its cache refs were not.
    CacheRefs(CacheRefsError),
}

impl fmt::Display for CloseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Drafts(error) => write!(f, "{error}"),
            Self::CacheRefs(error) => write!(f, "{error}"),
        }
    }
}

/// Ends `instance` of the workspace held under `draft`, only where its version is still
/// `version`: removes the draft and then the instance's cache refs.
pub(crate) async fn close(
    drafts: &dyn DraftStore,
    cache_refs: &dyn CacheRefs,
    repository: RepositoryId,
    draft: &DraftId,
    instance: Instance,
    version: u64,
) -> Result<(), CloseError> {
    drafts
        .remove(repository, draft, instance, version)
        .await
        .map_err(CloseError::Drafts)?;
    remove_workspace_cache_refs(cache_refs, repository, instance)
        .await
        .map_err(CloseError::CacheRefs)
}
