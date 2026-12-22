//! Derived data that records what it is asked for, so a scenario can assert what was computed
//! and what was walked.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use app::domain::source::address::Address;
use app::domain::source::ancestry::Skip;
use app::domain::source::blame::Blame;
use app::domain::source::file_version::FileVersionNode;
use app::domain::source::path::Path;
use app::domain::source::tree::Tree;
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::source::derived_data::{DerivedData, DerivedDataError};

/// Records the trees read and the blames stored, and otherwise answers as `inner` does.
pub(crate) struct RecordedDerived {
    inner: Arc<dyn DerivedData>,
    /// The addresses of the trees asked for, in order.
    pub(crate) trees_read: Mutex<Vec<Address>>,
    /// The nodes whose blame was stored, in order.
    pub(crate) blames_put: Mutex<Vec<Address>>,
}

impl RecordedDerived {
    /// A record, still empty, over `inner`.
    pub(crate) fn new(inner: Arc<dyn DerivedData>) -> Self {
        Self {
            inner,
            trees_read: Mutex::new(Vec::new()),
            blames_put: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait::async_trait]
impl DerivedData for RecordedDerived {
    async fn put_trees(
        &self,
        repository: RepositoryId,
        changeset: Address,
        root: Address,
        trees: BTreeMap<Address, Tree>,
    ) -> Result<(), DerivedDataError> {
        self.inner
            .put_trees(repository, changeset, root, trees)
            .await
    }

    async fn root(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<Address, DerivedDataError> {
        self.inner.root(repository, changeset).await
    }

    async fn tree(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<Tree, DerivedDataError> {
        if let Ok(mut read) = self.trees_read.lock() {
            read.push(address);
        }
        self.inner.tree(repository, address).await
    }

    async fn put_file_versions(
        &self,
        repository: RepositoryId,
        changeset: Address,
        value: BTreeMap<Path, Address>,
        nodes: BTreeMap<Address, FileVersionNode>,
    ) -> Result<(), DerivedDataError> {
        self.inner
            .put_file_versions(repository, changeset, value, nodes)
            .await
    }

    async fn file_versions(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<Option<BTreeMap<Path, Address>>, DerivedDataError> {
        self.inner.file_versions(repository, changeset).await
    }

    async fn file_version_node(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<FileVersionNode, DerivedDataError> {
        self.inner.file_version_node(repository, address).await
    }

    async fn put_blame(
        &self,
        repository: RepositoryId,
        node: Address,
        blame: Blame,
    ) -> Result<(), DerivedDataError> {
        if let Ok(mut put) = self.blames_put.lock() {
            put.push(node);
        }
        self.inner.put_blame(repository, node, blame).await
    }

    async fn blame(
        &self,
        repository: RepositoryId,
        node: Address,
    ) -> Result<Option<Blame>, DerivedDataError> {
        self.inner.blame(repository, node).await
    }

    async fn put_skip(
        &self,
        repository: RepositoryId,
        changeset: Address,
        skip: Skip,
    ) -> Result<(), DerivedDataError> {
        self.inner.put_skip(repository, changeset, skip).await
    }

    async fn skip(
        &self,
        repository: RepositoryId,
        changeset: Address,
    ) -> Result<Option<Skip>, DerivedDataError> {
        self.inner.skip(repository, changeset).await
    }
}
