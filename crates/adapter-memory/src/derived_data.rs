use std::collections::BTreeMap;
use std::sync::Mutex;

use app::domain::index::blame::Blame;
use app::domain::index::file_version::FileVersionNode;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::ancestry::Skip;
use app::domain::store::path::Path;
use app::domain::store::tree::Tree;
use app::port::driven::index::derived_data::{DerivedData, DerivedDataError};
use app::port::driven::store::commits::NewCommit;

use crate::lock;

/// Derived data in memory.
#[derive(Default)]
pub struct MemoryDerivedData {
    roots: Mutex<BTreeMap<(RepositoryId, Address), Address>>,
    trees: Mutex<BTreeMap<(RepositoryId, Address), Tree>>,
    file_versions: Mutex<BTreeMap<(RepositoryId, Address), BTreeMap<Path, Address>>>,
    file_version_nodes: Mutex<BTreeMap<(RepositoryId, Address), FileVersionNode>>,
    skips: Mutex<BTreeMap<(RepositoryId, Address), Skip>>,
    blames: Mutex<BTreeMap<(RepositoryId, Address), Blame>>,
}

impl MemoryDerivedData {
    /// Stores the folders, the root and the skip list entry of the commit `id`.
    pub(crate) fn write(&self, repository: RepositoryId, id: Address, commit: &NewCommit) {
        lock(&self.trees).extend(
            commit
                .folders
                .iter()
                .map(|(address, tree)| ((repository, *address), tree.clone())),
        );
        lock(&self.roots).insert((repository, id), commit.root);
        lock(&self.skips).insert((repository, id), commit.skip);
    }
}

#[async_trait::async_trait]
impl DerivedData for MemoryDerivedData {
    async fn root(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<Address, DerivedDataError> {
        lock(&self.roots)
            .get(&(repository, changeset))
            .copied()
            .ok_or(DerivedDataError::NotFound(changeset))
    }

    async fn tree(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<Tree, DerivedDataError> {
        lock(&self.trees)
            .get(&(repository, address))
            .cloned()
            .ok_or(DerivedDataError::NotFound(address))
    }

    async fn put_file_versions(
        &self,
        repository: RepositoryId,
        changeset: Address,
        value: BTreeMap<Path, Address>,
        nodes: BTreeMap<Address, FileVersionNode>,
    ) -> Result<(), DerivedDataError> {
        lock(&self.file_version_nodes).extend(
            nodes
                .into_iter()
                .map(|(address, node)| ((repository, address), node)),
        );
        lock(&self.file_versions).insert((repository, changeset), value);
        Ok(())
    }

    async fn file_versions(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<Option<BTreeMap<Path, Address>>, DerivedDataError> {
        Ok(lock(&self.file_versions)
            .get(&(repository, changeset))
            .cloned())
    }

    async fn file_version_node(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<FileVersionNode, DerivedDataError> {
        lock(&self.file_version_nodes)
            .get(&(repository, address))
            .cloned()
            .ok_or(DerivedDataError::NotFound(address))
    }

    async fn put_skip(
        &self,
        repository: RepositoryId,
        changeset: Address,
        skip: Skip,
    ) -> Result<(), DerivedDataError> {
        lock(&self.skips).insert((repository, changeset), skip);
        Ok(())
    }

    async fn skip(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<Option<Skip>, DerivedDataError> {
        Ok(lock(&self.skips).get(&(repository, changeset)).copied())
    }

    async fn put_blame(
        &self,
        repository: RepositoryId,
        node: Address,
        blame: Blame,
    ) -> Result<(), DerivedDataError> {
        lock(&self.blames)
            .entry((repository, node))
            .or_insert(blame);
        Ok(())
    }

    async fn blame(
        &self,
        repository: RepositoryId,
        node: Address,
    ) -> Result<Option<Blame>, DerivedDataError> {
        Ok(lock(&self.blames).get(&(repository, node)).cloned())
    }
}
