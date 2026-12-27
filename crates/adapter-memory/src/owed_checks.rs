use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::port::driven::checks::owed_checks::{OwedCheck, OwedChecks, OwedChecksError};

use crate::lock;

pub(crate) type Entries = Arc<Mutex<BTreeSet<(RepositoryId, Address)>>>;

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
    async fn of(&self, repository: RepositoryId) -> Result<BTreeSet<Address>, OwedChecksError> {
        Ok(lock(&self.entries)
            .iter()
            .filter(|(of, _)| *of == repository)
            .map(|&(_, changeset)| changeset)
            .collect())
    }

    async fn delete(&self, owed: OwedCheck) -> Result<(), OwedChecksError> {
        lock(&self.entries).remove(&(owed.repository, owed.changeset));
        Ok(())
    }
}
