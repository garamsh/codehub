//! The changeset log: a repository's changesets and the refs naming them (ADR 0012).

use std::collections::BTreeMap;
use std::fmt;

use crate::domain::ledger::changeset::Changeset;
use crate::domain::ledger::proposal::ProposalName;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::encoding::EncodeError;
use crate::domain::store::path::Path;

/// A named ref of a repository.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Ref {
    /// What agents base their work on, and what landing advances.
    Main,
    /// The newest changeset on `main` whose blocking checks have all passed; it only moves
    /// forward along `main`.
    LastGreen,
    /// The newest changeset on `main` at which the checks of this folder, and every check they
    /// need, have passed; it only moves forward along `main` (ADR 0074). The root has none.
    FolderLastGreen(Path),
    /// `proposal/<name>`: a change put forward for review without landing it, which may point at
    /// any changeset of the repository (ADR 0105).
    Proposal(ProposalName),
}

/// Holds the changesets of each repository and moves its refs. Each operation reads or writes the
/// log of the repository it is given.
#[async_trait::async_trait]
pub trait ChangesetLog: Send + Sync {
    /// Appends `changeset` and returns its identifier, its address. Appending moves no ref.
    ///
    /// # Errors
    ///
    /// [`ChangesetLogError::Encode`] where the changeset has no encoding.
    async fn append(
        &self,
        repository: RepositoryId,
        changeset: Changeset,
    ) -> Result<Address, ChangesetLogError>;

    /// The changeset identified by `id`.
    ///
    /// # Errors
    ///
    /// [`ChangesetLogError::NotFound`] where the log holds no such changeset.
    async fn get(
        &self,
        repository: RepositoryId,
        id: Address,
    ) -> Result<Changeset, ChangesetLogError>;

    /// The changesets from `head` back to `base`, exclusive, following first parents, newest
    /// first: empty where `head` is `base`. `None` where `base` is not on the first-parent chain
    /// of `head`, which includes a `head` of `None` and a `base` that is not `None`. At most
    /// `limit` changesets are returned.
    ///
    /// # Errors
    ///
    /// [`ChangesetLogError::NotFound`] where the log lacks a changeset the chain passes through,
    /// or lacks `base` itself where `base` is not on the chain. [`ChangesetLogError::Backend`]
    /// where the chain is longer than `limit` before it reaches `base`.
    async fn first_parent_chain(
        &self,
        repository: RepositoryId,
        head: Option<Address>,
        base: Option<Address>,
        limit: usize,
    ) -> Result<Option<Vec<Changeset>>, ChangesetLogError>;

    /// `head` and its first parents after it, newest first, each with its identifier: at most
    /// `limit` of them, fewer where the chain ends first. Reading the next part of the chain is
    /// asking again with the first parent of the last one returned.
    ///
    /// The default reads them one at a time through [`ChangesetLog::get`]; a log that can read a
    /// chain at once overrides it.
    ///
    /// # Errors
    ///
    /// [`ChangesetLogError::NotFound`] where the log lacks `head` or a changeset the chain passes
    /// through.
    async fn first_parents(
        &self,
        repository: RepositoryId,
        head: Address,
        limit: usize,
    ) -> Result<Vec<(Address, Changeset)>, ChangesetLogError> {
        let mut chain = Vec::new();
        let mut next = Some(head);
        while let Some(id) = next.filter(|_| chain.len() < limit) {
            let changeset = self.get(repository, id).await?;
            next = changeset.parents.first().copied();
            chain.push((id, changeset));
        }
        Ok(chain)
    }

    /// The changeset `name` points at; `None` before it is first set.
    ///
    /// # Errors
    ///
    /// The log's [`ChangesetLogError`].
    async fn read_ref(
        &self,
        repository: RepositoryId,
        name: Ref,
    ) -> Result<Option<Address>, ChangesetLogError>;

    /// Points `name` at `new` where it still points at `expected`, and leaves it unchanged
    /// otherwise.
    ///
    /// A swap of [`Ref::Main`] lands `new`, and writes with it, both or neither, the entry of
    /// the checks it owes, which [`OwedChecks`](super::owed_checks::OwedChecks) reads (ADR 0076).
    ///
    /// # Errors
    ///
    /// [`ChangesetLogError::RefMoved`] where `name` no longer points at `expected`.
    async fn compare_and_swap(
        &self,
        repository: RepositoryId,
        name: Ref,
        expected: Option<Address>,
        new: Address,
    ) -> Result<(), ChangesetLogError>;

    /// Removes `name` where it still points at `expected`, and leaves it unchanged otherwise.
    ///
    /// # Errors
    ///
    /// [`ChangesetLogError::RefMoved`] where `name` does not point at `expected`.
    async fn delete_ref(
        &self,
        repository: RepositoryId,
        name: Ref,
        expected: Address,
    ) -> Result<(), ChangesetLogError>;

    /// Every folder that has a [`Ref::FolderLastGreen`], with the changeset it points at.
    ///
    /// # Errors
    ///
    /// The log's [`ChangesetLogError`].
    async fn folder_refs(
        &self,
        repository: RepositoryId,
    ) -> Result<BTreeMap<Path, Address>, ChangesetLogError>;

    /// Every [`Ref::Proposal`] of the repository, with the changeset it points at.
    ///
    /// # Errors
    ///
    /// The log's [`ChangesetLogError`].
    async fn proposal_refs(
        &self,
        repository: RepositoryId,
    ) -> Result<BTreeMap<ProposalName, Address>, ChangesetLogError>;

    /// Up to `limit` of the repository's changesets, on any ref or none, with their identifiers,
    /// by identifier from the first after `after`; what a collection sweep reads to find the
    /// objects the log references (ADR 0083).
    ///
    /// # Errors
    ///
    /// The log's [`ChangesetLogError`].
    async fn changesets(
        &self,
        repository: RepositoryId,
        after: Option<Address>,
        limit: usize,
    ) -> Result<Vec<(Address, Changeset)>, ChangesetLogError>;
}

/// Why the changeset log refused or did not answer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ChangesetLogError {
    /// The log holds no changeset with this identifier.
    NotFound(Address),
    /// A compare-and-swap found the ref pointing elsewhere; the ref was not moved.
    RefMoved {
        /// Where the ref points.
        current: Option<Address>,
    },
    /// A changeset has no encoding, so no identifier.
    Encode(EncodeError),
    /// The log's backend failed; carries a description.
    Backend(String),
}

impl fmt::Display for ChangesetLogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "no changeset {id}"),
            Self::RefMoved {
                current: Some(current),
            } => write!(f, "the ref moved to {current}"),
            Self::RefMoved { current: None } => write!(f, "the ref was unset"),
            Self::Encode(error) => write!(f, "{error}"),
            Self::Backend(description) => write!(f, "changeset log failed: {description}"),
        }
    }
}

impl std::error::Error for ChangesetLogError {}
