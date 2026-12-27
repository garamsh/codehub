//! Creating, moving and deleting proposal refs: each points at a changeset made of its proposer's
//! draft on the draft's base, appended to the log without moving `main`, and each is changed by a
//! compare-and-swap on that ref alone (ADR 0105). Whether the caller may is decided before any of
//! these.

use std::fmt::Display;

use crate::domain::ledger::changeset::Changeset;
use crate::domain::ledger::proposal::ProposalName;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::workspaces::draft::Draft;
use crate::port::driven::index::derived_data::DerivedData;
use crate::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use crate::port::driven::store::commits::Commits;
use crate::port::driven::store::object_store::ObjectStore;
use crate::port::driving::workspaces::source_control::{LandError, Landing, ProposalError};
use crate::use_case::ledger::land::{added_objects, drop_deletions_of_nothing, new_commit};

/// The driven ports a proposal ref is made and changed over.
pub(crate) struct Proposing<'a> {
    pub(crate) log: &'a dyn ChangesetLog,
    pub(crate) derived: &'a dyn DerivedData,
    pub(crate) commits: &'a dyn Commits,
    pub(crate) objects: &'a dyn ObjectStore,
}

impl Proposing<'_> {
    /// Makes a changeset of `staged`'s changes on its base, authored by `author` as `landing`
    /// says, and points the proposal ref `name` at it where the ref is at `expected`, creating it
    /// where `expected` is `None`, under a name Git accepts. Returns the changeset's identifier.
    ///
    /// # Errors
    ///
    /// [`ProposalError`], naming why the ref was not changed. A changeset appended before a
    /// compare-and-swap that fails stays in the log, as a landing's does.
    pub(crate) async fn put(
        &self,
        repository: RepositoryId,
        name: &ProposalName,
        author: &(impl Display + ?Sized),
        staged: Draft,
        landing: Landing,
        expected: Option<Address>,
    ) -> Result<Address, ProposalError> {
        if expected.is_none() {
            name.check_new().map_err(ProposalError::Name)?;
        }
        let mut changes = staged.changes;
        drop_deletions_of_nothing(self.derived, repository, staged.base, &mut changes)
            .await
            .map_err(LandError::from)?;
        let changeset = Changeset {
            parents: staged.base.into_iter().collect(),
            author: author.to_string(),
            timestamp: landing.timestamp,
            message: landing.message,
            changes,
        };
        let added = added_objects(self.objects, repository, &changeset)
            .await
            .map_err(LandError::from)?;
        let commit = new_commit(self.log, self.derived, repository, &changeset, added).await?;
        let id = commit.id();
        self.commits
            .write(repository, &commit)
            .await
            .map_err(|error| LandError::Objects(error.into()))?;
        self.log
            .compare_and_swap(repository, Ref::Proposal(name.clone()), expected, id)
            .await?;
        Ok(id)
    }

    /// Removes the proposal ref `name` where it points at `expected`.
    ///
    /// # Errors
    ///
    /// [`ProposalError::Missing`] where there is no such ref, and [`ProposalError::Moved`] where
    /// it points elsewhere.
    pub(crate) async fn delete(
        &self,
        repository: RepositoryId,
        name: &ProposalName,
        expected: Address,
    ) -> Result<(), ProposalError> {
        let proposal = Ref::Proposal(name.clone());
        if self
            .log
            .read_ref(repository, proposal.clone())
            .await?
            .is_none()
        {
            return Err(ProposalError::Missing(name.clone()));
        }
        Ok(self.log.delete_ref(repository, proposal, expected).await?)
    }
}
