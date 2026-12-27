use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use app::domain::ledger::changeset::Changeset;
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::store::collection_marks::CollectionMarks;
use app::port::driven::store::commits::{Commits, CommitsError, HOLD, NewCommit};

use crate::{MemoryChangesetLog, MemoryCollectionMarks, MemoryDerivedData};

/// The commits in memory, written into the log and the derived data that read them.
pub struct MemoryCommits {
    log: Arc<MemoryChangesetLog>,
    derived: Arc<MemoryDerivedData>,
    marks: Arc<MemoryCollectionMarks>,
}

impl MemoryCommits {
    /// Commits that `log` and `derived` read, whose objects `marks` marks.
    #[must_use]
    pub const fn new(
        log: Arc<MemoryChangesetLog>,
        derived: Arc<MemoryDerivedData>,
        marks: Arc<MemoryCollectionMarks>,
    ) -> Self {
        Self {
            log,
            derived,
            marks,
        }
    }
}

#[async_trait::async_trait]
impl Commits for MemoryCommits {
    async fn write(
        &self,
        repository: RepositoryId,
        commit: &NewCommit,
    ) -> Result<i64, CommitsError> {
        let changeset = Changeset::decode(&commit.encoding)
            .map_err(|error| CommitsError::Backend(error.to_string()))?;
        let claimed = self
            .marks
            .keep(repository, &commit.adds)
            .await
            .map_err(|error| CommitsError::Backend(error.to_string()))?;
        if let Some(address) = claimed.into_iter().next() {
            return Err(CommitsError::Missing(address));
        }
        let id = commit.id();
        self.derived.write(repository, id, commit);
        self.log.write(repository, id, changeset);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| {
                i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
            });
        Ok(now.saturating_add(HOLD))
    }
}
