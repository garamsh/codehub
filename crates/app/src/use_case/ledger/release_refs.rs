//! Creating, moving and deleting release refs: only forward, only to a changeset of `main` at or
//! before the last-green that bounds the ref, each by a compare-and-swap on that ref alone
//! (ADR 0074). Whether the caller may is decided before any of these.

use crate::domain::ledger::release::{ReleaseName, ReleaseRef};
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::path::Path;
use crate::port::driven::index::derived_data::DerivedData;
use crate::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use crate::port::driven::ledger::release_refs::ReleaseRefs;
use crate::port::driving::workspaces::source_control::{ReleaseChange, ReleaseError};
use crate::use_case::index::ancestry::is_first_parent_ancestor;

/// The driven ports a release ref is checked and changed over.
pub(crate) struct Releasing<'a> {
    pub(crate) log: &'a dyn ChangesetLog,
    pub(crate) derived: &'a dyn DerivedData,
    pub(crate) releases: &'a dyn ReleaseRefs,
}

impl Releasing<'_> {
    /// Creates or moves the release ref `name` as `change` says, and returns it as it then is.
    ///
    /// # Errors
    ///
    /// [`ReleaseError`], naming why the ref was not changed.
    pub(crate) async fn put(
        &self,
        repository: RepositoryId,
        name: &ReleaseName,
        change: ReleaseChange,
    ) -> Result<ReleaseRef, ReleaseError> {
        match change {
            ReleaseChange::Create { target, folder } => {
                self.create(
                    repository,
                    ReleaseRef {
                        name: name.clone(),
                        target,
                        folder,
                    },
                )
                .await
            }
            ReleaseChange::Move { expected, target } => {
                self.advance(repository, name, expected, target).await
            }
        }
    }

    /// Removes the release ref `name` where it points at `expected`.
    ///
    /// # Errors
    ///
    /// [`ReleaseError`], naming why the ref was not removed.
    pub(crate) async fn delete(
        &self,
        repository: RepositoryId,
        name: &ReleaseName,
        expected: Address,
    ) -> Result<(), ReleaseError> {
        if self.releases.get(repository, name).await?.is_none() {
            return Err(ReleaseError::Missing(name.clone()));
        }
        Ok(self.releases.delete(repository, name, expected).await?)
    }

    async fn create(
        &self,
        repository: RepositoryId,
        created: ReleaseRef,
    ) -> Result<ReleaseRef, ReleaseError> {
        created.name.check_new().map_err(ReleaseError::Name)?;
        if let Some(held) = self.releases.get(repository, &created.name).await? {
            return Err(ReleaseError::Moved {
                current: Some(held.target),
            });
        }
        self.require_green(repository, created.folder.as_ref(), created.target)
            .await?;
        self.releases.create(repository, &created).await?;
        Ok(created)
    }

    async fn advance(
        &self,
        repository: RepositoryId,
        name: &ReleaseName,
        expected: Address,
        target: Address,
    ) -> Result<ReleaseRef, ReleaseError> {
        let held = self.releases.get(repository, name).await?;
        let current = held.as_ref().map(|held| held.target);
        let Some(held) = held.filter(|held| held.target == expected) else {
            return Err(ReleaseError::Moved { current });
        };
        let forward = is_first_parent_ancestor::<ReleaseError>(
            self.log,
            self.derived,
            repository,
            held.target,
            target,
        )
        .await?;
        if !forward {
            return Err(ReleaseError::Backward {
                current: held.target,
            });
        }
        self.require_green(repository, held.folder.as_ref(), target)
            .await?;
        self.releases.advance(repository, &held, target).await?;
        Ok(ReleaseRef { target, ..held })
    }

    /// Requires `target` to be on `main`'s first-parent chain at or before the last-green that
    /// bounds a ref of `folder`. A last-green never moves back, so what holds here still
    /// holds when the ref is changed.
    async fn require_green(
        &self,
        repository: RepositoryId,
        folder: Option<&Path>,
        target: Address,
    ) -> Result<(), ReleaseError> {
        let bound = self.log.read_ref(repository, bound_ref(folder)).await?;
        let green = match bound {
            Some(bound) => {
                is_first_parent_ancestor::<ReleaseError>(
                    self.log,
                    self.derived,
                    repository,
                    target,
                    bound,
                )
                .await?
            }
            None => false,
        };
        if green {
            Ok(())
        } else {
            Err(ReleaseError::NotGreen { last_green: bound })
        }
    }
}

/// The ref that bounds a release ref of `folder`.
fn bound_ref(folder: Option<&Path>) -> Ref {
    match folder {
        None => Ref::LastGreen,
        Some(folder) => Ref::FolderLastGreen(folder.clone()),
    }
}
