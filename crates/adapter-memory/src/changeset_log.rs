use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use app::domain::ledger::changeset::Changeset;
use app::domain::ledger::proposal::ProposalName;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::path::Path;
use app::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError, Ref};

use crate::lock;
use crate::owed_checks::{Entries, Entry, MemoryOwedChecks};

/// A changeset log in memory.
#[derive(Default)]
pub struct MemoryChangesetLog {
    changesets: Mutex<BTreeMap<(RepositoryId, Address), Changeset>>,
    refs: Mutex<BTreeMap<(RepositoryId, Ref), Address>>,
    owed: Entries,
}

impl MemoryChangesetLog {
    /// The owed checks this log's swaps of `main` write.
    #[must_use]
    pub fn owed_checks(&self) -> MemoryOwedChecks {
        MemoryOwedChecks::new(Arc::clone(&self.owed))
    }

    /// Stores `changeset` under `id`, its identifier.
    pub(crate) fn write(&self, repository: RepositoryId, id: Address, changeset: Changeset) {
        lock(&self.changesets).insert((repository, id), changeset);
    }

    /// Where the ref `name` of `repository` points.
    pub(crate) fn at(&self, repository: RepositoryId, name: Ref) -> Option<Address> {
        lock(&self.refs).get(&(repository, name)).copied()
    }

    /// Points the ref `name` at `new` where it points at `expected`, or says where it points.
    pub(crate) fn swap(
        &self,
        repository: RepositoryId,
        name: Ref,
        expected: Option<Address>,
        new: Address,
    ) -> Result<(), Option<Address>> {
        let mut refs = lock(&self.refs);
        let key = (repository, name);
        let current = refs.get(&key).copied();
        if current != expected {
            return Err(current);
        }
        let moved_main = key.1 == Ref::Main;
        refs.insert(key, new);
        if moved_main {
            let written_at = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| {
                    i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
                });
            lock(&self.owed).insert(
                (repository, new),
                Entry {
                    written_at,
                    lease_expires_at: None,
                },
            );
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl ChangesetLog for MemoryChangesetLog {
    async fn append(
        &self,
        repository: RepositoryId,
        changeset: Changeset,
    ) -> Result<Address, ChangesetLogError> {
        let id = changeset.id().map_err(ChangesetLogError::Encode)?;
        self.write(repository, id, changeset);
        Ok(id)
    }

    async fn get(
        &self,
        repository: RepositoryId,
        id: Address,
    ) -> Result<Changeset, ChangesetLogError> {
        lock(&self.changesets)
            .get(&(repository, id))
            .cloned()
            .ok_or(ChangesetLogError::NotFound(id))
    }

    async fn first_parent_chain(
        &self,
        repository: RepositoryId,
        head: Option<Address>,
        base: Option<Address>,
        limit: usize,
    ) -> Result<Option<Vec<Changeset>>, ChangesetLogError> {
        let changesets = lock(&self.changesets);
        let mut chain = Vec::new();
        let mut at = head;
        while at != base {
            let Some(id) = at else {
                return match base {
                    Some(base) if !changesets.contains_key(&(repository, base)) => {
                        Err(ChangesetLogError::NotFound(base))
                    }
                    _ => Ok(None),
                };
            };
            if chain.len() == limit {
                return Err(ChangesetLogError::Backend(format!(
                    "the first-parent chain is longer than {limit}"
                )));
            }
            let changeset = changesets
                .get(&(repository, id))
                .ok_or(ChangesetLogError::NotFound(id))?;
            at = changeset.parents.first().copied();
            chain.push(changeset.clone());
        }
        Ok(Some(chain))
    }

    async fn read_ref(
        &self,
        repository: RepositoryId,
        name: Ref,
    ) -> Result<Option<Address>, ChangesetLogError> {
        Ok(self.at(repository, name))
    }

    async fn compare_and_swap(
        &self,
        repository: RepositoryId,
        name: Ref,
        expected: Option<Address>,
        new: Address,
    ) -> Result<(), ChangesetLogError> {
        self.swap(repository, name, expected, new)
            .map_err(|current| ChangesetLogError::RefMoved { current })
    }

    async fn delete_ref(
        &self,
        repository: RepositoryId,
        name: Ref,
        expected: Address,
    ) -> Result<(), ChangesetLogError> {
        let mut refs = lock(&self.refs);
        let key = (repository, name);
        let current = refs.get(&key).copied();
        if current != Some(expected) {
            return Err(ChangesetLogError::RefMoved { current });
        }
        refs.remove(&key);
        Ok(())
    }

    async fn folder_refs(
        &self,
        repository: RepositoryId,
    ) -> Result<BTreeMap<Path, Address>, ChangesetLogError> {
        Ok(lock(&self.refs)
            .iter()
            .filter(|((of, _), _)| *of == repository)
            .filter_map(|((_, name), target)| match name {
                Ref::FolderLastGreen(folder) => Some((folder.clone(), *target)),
                Ref::Main | Ref::LastGreen | Ref::Proposal(_) => None,
            })
            .collect())
    }

    async fn proposal_refs(
        &self,
        repository: RepositoryId,
    ) -> Result<BTreeMap<ProposalName, Address>, ChangesetLogError> {
        Ok(lock(&self.refs)
            .iter()
            .filter(|((of, _), _)| *of == repository)
            .filter_map(|((_, name), target)| match name {
                Ref::Proposal(proposal) => Some((proposal.clone(), *target)),
                Ref::Main | Ref::LastGreen | Ref::FolderLastGreen(_) => None,
            })
            .collect())
    }

    async fn changesets(
        &self,
        repository: RepositoryId,
        after: Option<Address>,
        limit: usize,
    ) -> Result<Vec<(Address, Changeset)>, ChangesetLogError> {
        Ok(lock(&self.changesets)
            .iter()
            .filter(|((of, id), _)| *of == repository && after.is_none_or(|after| *id > after))
            .take(limit)
            .map(|((_, id), changeset)| (*id, changeset.clone()))
            .collect())
    }
}
