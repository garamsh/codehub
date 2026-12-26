use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::port::driven::checks::owed_checks::{OwedCheck, OwedChecks, OwedChecksError};

use crate::lock;

/// When an entry was written, and until when it is claimed.
#[derive(Clone, Copy)]
pub(crate) struct Entry {
    pub(crate) written_at: i64,
    pub(crate) lease_expires_at: Option<i64>,
}

pub(crate) type Entries = Arc<Mutex<BTreeMap<(RepositoryId, Address), Entry>>>;

/// The owed checks a [`crate::MemoryChangesetLog`] writes.
pub struct MemoryOwedChecks {
    entries: Entries,
}

impl MemoryOwedChecks {
    pub(crate) const fn new(entries: Entries) -> Self {
        Self { entries }
    }
}

#[async_trait::async_trait]
impl OwedChecks for MemoryOwedChecks {
    async fn claim(
        &self,
        now: i64,
        written_before: i64,
        lease: i64,
    ) -> Result<Option<OwedCheck>, OwedChecksError> {
        let mut entries = lock(&self.entries);
        let oldest = entries
            .iter_mut()
            .filter(|(_, entry)| {
                entry.written_at <= written_before
                    && entry.lease_expires_at.is_none_or(|until| until <= now)
            })
            .min_by_key(|(_, entry)| entry.written_at);
        Ok(oldest.map(|(&(repository, changeset), entry)| {
            entry.lease_expires_at = Some(now.saturating_add(lease));
            OwedCheck {
                repository,
                changeset,
            }
        }))
    }

    async fn delete(&self, owed: OwedCheck) -> Result<(), OwedChecksError> {
        lock(&self.entries).remove(&(owed.repository, owed.changeset));
        Ok(())
    }
}
