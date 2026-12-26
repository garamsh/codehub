//! Expiry: closes every workspace not recorded into for the idle time, without landing it
//! (ADR 0075).
//!
//! Each close is a compare-and-swap at the version the sweep read, so a workspace recorded into
//! meanwhile stays. A workspace with a run that has not ended does not expire. Replicas may sweep
//! at once: one of them closes each workspace and the others find it gone.

use std::sync::Arc;
use std::time::Duration;

use crate::port::driven::checks::cache_refs::CacheRefs;
use crate::port::driven::checks::job_queue::JobQueue;
use crate::port::driven::workspaces::draft_store::{DraftStore, DraftStoreError, IdleDraft};
use crate::use_case::environment::BackgroundEnvironment;
use crate::use_case::workspaces::close::{CloseError, close};

/// How long [`WorkspaceExpiry::run`] waits between sweeps.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The driven ports expiry is built over.
pub struct ExpiryAdapters {
    /// Holds the drafts.
    pub drafts: Arc<dyn DraftStore>,
    /// Says which workspaces have a run that has not ended.
    pub queue: Arc<dyn JobQueue>,
    /// Holds the cache refs, whose workspace refs an expiry removes.
    pub cache_refs: Arc<dyn CacheRefs>,
}

/// Closes the idle workspaces.
pub struct WorkspaceExpiry<E> {
    adapters: ExpiryAdapters,
    environment: Arc<E>,
    idle: Duration,
}

impl<E> WorkspaceExpiry<E> {
    /// Expiry of the workspaces not recorded into for `idle`.
    pub const fn new(adapters: ExpiryAdapters, environment: Arc<E>, idle: Duration) -> Self {
        Self {
            adapters,
            environment,
            idle,
        }
    }
}

impl<E> WorkspaceExpiry<E>
where
    E: BackgroundEnvironment + Send + Sync,
{
    /// Sweeps every [`SWEEP_INTERVAL`] until the future is dropped.
    pub async fn run(&self) {
        loop {
            self.sweep().await;
            self.environment.sleep(SWEEP_INTERVAL).await;
        }
    }

    /// One pass over the idle workspaces. A failure is logged, and the workspace it concerns is
    /// left for a later sweep.
    pub async fn sweep(&self) {
        let idle = i64::try_from(self.idle.as_secs()).unwrap_or(i64::MAX);
        let before = self.environment.now().saturating_sub(idle);
        match self.adapters.drafts.idle(before).await {
            Ok(found) => {
                for workspace in found {
                    self.expire(workspace).await;
                }
            }
            Err(error) => self.environment.log(&format!("{error}")),
        }
    }

    async fn expire(&self, workspace: IdleDraft) {
        let IdleDraft {
            repository,
            draft,
            instance,
            version,
        } = workspace;
        let failed = |cause: String| {
            self.environment.log(&format!(
                "repository {repository}: workspace {draft}: {cause}"
            ));
        };
        match self
            .adapters
            .queue
            .open_runs(repository, draft.principal, &draft.name, instance)
            .await
        {
            Ok(runs) if runs.is_empty() => {}
            Ok(_) => return,
            Err(error) => return failed(format!("{error}")),
        }
        match close(
            &*self.adapters.drafts,
            &*self.adapters.cache_refs,
            repository,
            &draft,
            instance,
            version,
        )
        .await
        {
            // Recorded into since the sweep read it, or closed by someone else.
            Ok(())
            | Err(CloseError::Drafts(
                DraftStoreError::Moved { .. } | DraftStoreError::NotFound(_),
            )) => {}
            Err(error) => failed(format!("{error}")),
        }
    }
}
