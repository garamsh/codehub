use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use app::domain::ledger::changeset::Change;
use app::domain::organisation::actor::Actor;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::file::File;
use app::domain::store::path::Path;
use app::domain::workspaces::draft::{Draft, DraftId, Edit, Instance};
use app::port::driven::workspaces::draft_store::{DraftStore, DraftStoreError, IdleDraft};

use crate::lock;

/// Seconds since 1970-01-01T00:00:00Z.
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        })
}

/// A draft store in memory.
#[derive(Default)]
pub struct MemoryDraftStore {
    drafts: Mutex<BTreeMap<(RepositoryId, DraftId), Draft>>,
    instances: AtomicU64,
}

#[async_trait::async_trait]
impl DraftStore for MemoryDraftStore {
    async fn open(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
        base: Option<Address>,
        actor: Option<&Actor>,
    ) -> Result<Draft, DraftStoreError> {
        Ok(lock(&self.drafts)
            .entry((repository, draft.clone()))
            .or_insert_with(|| Draft {
                instance: Instance::new(self.instances.fetch_add(1, Ordering::Relaxed)),
                version: 0,
                base,
                description: String::new(),
                recorded_at: now(),
                changes: BTreeMap::new(),
                actor: actor.cloned(),
            })
            .clone())
    }

    async fn describe(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
        description: String,
    ) -> Result<(), DraftStoreError> {
        lock(&self.drafts)
            .get_mut(&(repository, draft.clone()))
            .map(|held| {
                held.description = description;
                held.recorded_at = now();
            })
            .ok_or_else(|| DraftStoreError::NotFound(draft.clone()))
    }

    async fn record(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
        instance: Instance,
        expected: u64,
        edits: BTreeMap<Path, Edit>,
    ) -> Result<(), DraftStoreError> {
        let mut drafts = lock(&self.drafts);
        let held = drafts
            .get_mut(&(repository, draft.clone()))
            .filter(|held| held.instance == instance)
            .ok_or_else(|| DraftStoreError::NotFound(draft.clone()))?;
        if held.version != expected {
            return Err(DraftStoreError::Moved {
                current: held.version,
            });
        }
        held.version += 1;
        held.recorded_at = now();
        for (path, edit) in edits {
            match edit {
                Edit::Record(change) => {
                    held.changes.insert(path, change);
                }
                Edit::Restore => {
                    held.changes.remove(&path);
                }
            }
        }
        Ok(())
    }

    async fn get(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
    ) -> Result<Draft, DraftStoreError> {
        lock(&self.drafts)
            .get(&(repository, draft.clone()))
            .cloned()
            .ok_or_else(|| DraftStoreError::NotFound(draft.clone()))
    }

    async fn remove(
        &self,
        repository: RepositoryId,
        draft: &DraftId,
        instance: Instance,
        expected: u64,
    ) -> Result<(), DraftStoreError> {
        let mut drafts = lock(&self.drafts);
        let key = (repository, draft.clone());
        let held = drafts
            .get(&key)
            .filter(|held| held.instance == instance)
            .ok_or_else(|| DraftStoreError::NotFound(draft.clone()))?;
        if held.version != expected {
            return Err(DraftStoreError::Moved {
                current: held.version,
            });
        }
        drafts.remove(&key);
        Ok(())
    }

    async fn idle(&self, before: i64) -> Result<Vec<IdleDraft>, DraftStoreError> {
        Ok(lock(&self.drafts)
            .iter()
            .filter(|(_, held)| held.recorded_at < before)
            .map(|((repository, draft), held)| IdleDraft {
                repository: *repository,
                draft: draft.clone(),
                instance: held.instance,
                version: held.version,
            })
            .collect())
    }

    async fn staged(&self, repository: RepositoryId) -> Result<Vec<File>, DraftStoreError> {
        Ok(lock(&self.drafts)
            .iter()
            .filter(|((of, _), _)| *of == repository)
            .flat_map(|(_, held)| held.changes.values())
            .filter_map(|change| match change {
                Change::File(file) => Some(*file),
                Change::Deletion => None,
            })
            .collect())
    }
}
