use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::port::driven::store::collection_marks::{CollectionMarks, CollectionMarksError, Mark};

use crate::lock;

/// The collection marks in memory; one lock serialises a claim and a reference's check, as the
/// database's row locks do.
#[derive(Default)]
pub struct MemoryCollectionMarks {
    marks: Mutex<BTreeMap<(RepositoryId, Address), Mark>>,
}

#[async_trait::async_trait]
impl CollectionMarks for MemoryCollectionMarks {
    async fn mark(
        &self,
        repository: RepositoryId,
        addresses: &[Address],
        now: i64,
    ) -> Result<(), CollectionMarksError> {
        let mut marks = lock(&self.marks);
        for address in addresses {
            marks.entry((repository, *address)).or_insert(Mark {
                address: *address,
                marked_at: now,
                claimed: false,
            });
        }
        Ok(())
    }

    async fn marks(&self, repository: RepositoryId) -> Result<Vec<Mark>, CollectionMarksError> {
        Ok(lock(&self.marks)
            .iter()
            .filter(|((of, _), _)| *of == repository)
            .map(|(_, mark)| *mark)
            .collect())
    }

    async fn claim(
        &self,
        repository: RepositoryId,
        addresses: &[Address],
    ) -> Result<Vec<Address>, CollectionMarksError> {
        let mut marks = lock(&self.marks);
        let mut claimed = Vec::new();
        for address in addresses {
            if let Some(mark) = marks.get_mut(&(repository, *address))
                && !mark.claimed
            {
                mark.claimed = true;
                claimed.push(*address);
            }
        }
        Ok(claimed)
    }

    async fn unmark(
        &self,
        repository: RepositoryId,
        addresses: &[Address],
    ) -> Result<(), CollectionMarksError> {
        let mut marks = lock(&self.marks);
        for address in addresses {
            marks.remove(&(repository, *address));
        }
        Ok(())
    }

    async fn keep(
        &self,
        repository: RepositoryId,
        addresses: &[Address],
    ) -> Result<BTreeSet<Address>, CollectionMarksError> {
        let mut marks = lock(&self.marks);
        let mut claimed = BTreeSet::new();
        for address in addresses {
            match marks.get(&(repository, *address)) {
                Some(mark) if mark.claimed => {
                    claimed.insert(*address);
                }
                Some(_) => {
                    marks.remove(&(repository, *address));
                }
                None => {}
            }
        }
        Ok(claimed)
    }
}
