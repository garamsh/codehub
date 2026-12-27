use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::port::driven::checks::check_positions::{Behind, CheckPositions, CheckPositionsError};

use crate::{MemoryChangesetLog, lock};

/// Where a repository is planned to, and until when it is claimed.
#[derive(Clone, Copy, Default)]
struct Position {
    planned: Option<Address>,
    lease_expires_at: Option<i64>,
    served_at: i64,
}

/// The positions checks are planned to, over the refs of a [`MemoryChangesetLog`].
pub struct MemoryCheckPositions {
    log: Arc<MemoryChangesetLog>,
    positions: Mutex<BTreeMap<RepositoryId, Position>>,
}

impl MemoryCheckPositions {
    /// No repository of `log` has a position yet.
    #[must_use]
    pub fn new(log: Arc<MemoryChangesetLog>) -> Self {
        Self {
            log,
            positions: Mutex::default(),
        }
    }
}

#[async_trait::async_trait]
impl CheckPositions for MemoryCheckPositions {
    async fn claim(&self, now: i64, lease: i64) -> Result<Option<Behind>, CheckPositionsError> {
        let mains = self.log.mains();
        let mut positions = lock(&self.positions);
        let due = mains
            .into_iter()
            .map(|(repository, main)| {
                let position = positions.get(&repository).copied().unwrap_or_default();
                (repository, main, position)
            })
            .filter(|(_, main, position)| {
                position.planned != Some(*main)
                    && position.lease_expires_at.is_none_or(|until| until <= now)
            })
            .min_by_key(|(repository, _, position)| (position.served_at, *repository));
        Ok(due.map(|(repository, main, position)| {
            positions.insert(
                repository,
                Position {
                    lease_expires_at: Some(now.saturating_add(lease)),
                    served_at: now,
                    ..position
                },
            );
            Behind {
                repository,
                planned: position.planned,
                main,
            }
        }))
    }

    async fn advance(
        &self,
        repository: RepositoryId,
        expected: Option<Address>,
        planned: Address,
        _ledger_position: Option<i64>,
        lease_expires_at: i64,
    ) -> Result<bool, CheckPositionsError> {
        Ok(match lock(&self.positions).get_mut(&repository) {
            Some(position) if position.planned == expected => {
                position.planned = Some(planned);
                position.lease_expires_at = Some(lease_expires_at);
                true
            }
            _ => false,
        })
    }

    async fn planned(
        &self,
        repository: RepositoryId,
    ) -> Result<Option<Address>, CheckPositionsError> {
        Ok(lock(&self.positions)
            .get(&repository)
            .and_then(|position| position.planned))
    }

    async fn release(&self, repository: RepositoryId) -> Result<(), CheckPositionsError> {
        if let Some(position) = lock(&self.positions).get_mut(&repository) {
            position.lease_expires_at = None;
        }
        Ok(())
    }
}
