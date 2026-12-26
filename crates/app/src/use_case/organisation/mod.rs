//! Enforcing the authorisation decision: the checks the use cases make before they act.
//!
//! The organisation system's use cases are declared below it.

pub mod administration;
pub mod authentication;
pub mod backup_bundle;
pub mod backups;
pub mod bundle_writing;
pub mod export_bundle;
pub mod import_bundle;
pub mod members;
pub mod ownership;
pub(super) mod principals;
pub mod prune_bundles;
pub mod purge;
pub mod relay;
pub mod repositories;

use std::collections::BTreeSet;

use crate::domain::organisation::name::{OrganisationName, RepositoryName};
use crate::domain::organisation::principal::Caller;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::path::Path;
use crate::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, AuthorisationError, Decision, Resource,
};
use crate::port::driven::organisation::membership::Access;
use crate::port::driven::organisation::repository_directory::RepositoryDirectory;
use crate::port::driving::organisation::AccessError;

const fn action(access: Access) -> Action {
    match access {
        Access::Read => Action::Read,
        Access::Write => Action::Write,
        Access::Run => Action::Run,
        Access::ImagePull => Action::ImagePull,
        Access::ImagePush => Action::ImagePush,
        Access::Release => Action::Release,
        Access::Propose => Action::Propose,
        Access::Secrets => Action::Secrets,
    }
}

/// Whether what `subject`'s token delegates covers `action`: always for a caller none acts for,
/// and for a caller an actor acts for only where its token's scope names the action (ADR 0102).
fn delegated(subject: &Caller, action: Action) -> bool {
    subject.act().is_none_or(|act| {
        act.delegation()
            .zip(action.scope_name())
            .is_some_and(|(delegation, name)| delegation.scope().names(name))
    })
}

/// Whether `subject` may take `action` on `resource`: denied without asking the decision port
/// where its token does not delegate the action (ADR 0102). Every decision of the use cases is
/// asked through this or [`decide_all`].
pub(crate) async fn decide(
    authorisation: &dyn AuthorisationDecision,
    subject: &Caller,
    action: Action,
    resource: &Resource,
) -> Result<Decision, AuthorisationError> {
    if delegated(subject, action) {
        authorisation.decide(subject, action, resource).await
    } else {
        Ok(Decision::Deny)
    }
}

/// Whether `subject` may take `action` on each of `resources`, one decision per resource in order:
/// all denied without asking the decision port where its token does not delegate the action
/// (ADR 0102).
pub(crate) async fn decide_all(
    authorisation: &dyn AuthorisationDecision,
    subject: &Caller,
    action: Action,
    resources: &[Resource],
) -> Result<Vec<Decision>, AuthorisationError> {
    if delegated(subject, action) {
        authorisation.decide_all(subject, action, resources).await
    } else {
        Ok(vec![Decision::Deny; resources.len()])
    }
}

pub(crate) async fn allowed(
    authorisation: &dyn AuthorisationDecision,
    subject: &Caller,
    action: Action,
    resource: &Resource,
) -> Result<bool, AuthorisationError> {
    Ok(decide(authorisation, subject, action, resource).await? == Decision::Allow)
}

/// Requires that `subject` may take `action` on `resource`.
pub(crate) async fn require(
    authorisation: &dyn AuthorisationDecision,
    subject: &Caller,
    action: Action,
    resource: &Resource,
) -> Result<(), AccessError> {
    if allowed(authorisation, subject, action, resource).await? {
        Ok(())
    } else {
        Err(AccessError::Denied(action))
    }
}

/// The organisation holding `repository` and the name it has there, where `subject` may read it.
pub(crate) async fn readable_repository(
    directory: &dyn RepositoryDirectory,
    authorisation: &dyn AuthorisationDecision,
    subject: &Caller,
    repository: RepositoryId,
) -> Result<(OrganisationName, RepositoryName), AccessError> {
    let not_found = AccessError::RepositoryNotFound(repository);
    let Some((organisation, name)) = directory.names_of(repository).await? else {
        return Err(not_found);
    };
    let resource = Resource::Repository {
        organisation: organisation.clone(),
        name: name.clone(),
        repository,
    };
    if allowed(authorisation, subject, Action::Read, &resource).await? {
        Ok((organisation, name))
    } else {
        Err(not_found)
    }
}

/// Each of `paths` in `repository` with whether `subject` holds `access` on it, asking the
/// decision port once.
async fn decide_paths<'p>(
    authorisation: &dyn AuthorisationDecision,
    subject: &Caller,
    organisation: &OrganisationName,
    name: &RepositoryName,
    repository: RepositoryId,
    access: Access,
    paths: impl IntoIterator<Item = &'p Path>,
) -> Result<Vec<(&'p Path, Decision)>, AuthorisationError> {
    let paths: Vec<&Path> = paths.into_iter().collect();
    let resources: Vec<Resource> = paths
        .iter()
        .map(|path| Resource::Path {
            organisation: organisation.clone(),
            name: name.clone(),
            repository,
            path: (*path).clone(),
        })
        .collect();
    let decisions = decide_all(authorisation, subject, action(access), &resources).await?;
    if decisions.len() != paths.len() {
        return Err(AuthorisationError::Backend(format!(
            "{} decisions for {} resources",
            decisions.len(),
            paths.len()
        )));
    }
    Ok(paths.into_iter().zip(decisions).collect())
}

/// Requires that `subject` holds `access` on every one of `paths` in `repository`, and names all
/// that it does not, asking the decision port once. Where its token does not delegate the action,
/// it is denied however many paths there are, none included (ADR 0102).
pub(crate) async fn require_paths<'p>(
    authorisation: &dyn AuthorisationDecision,
    subject: &Caller,
    organisation: &OrganisationName,
    name: &RepositoryName,
    repository: RepositoryId,
    access: Access,
    paths: impl IntoIterator<Item = &'p Path>,
) -> Result<(), AccessError> {
    if !delegated(subject, action(access)) {
        return Err(AccessError::Denied(action(access)));
    }
    let denied: BTreeSet<Path> = decide_paths(
        authorisation,
        subject,
        organisation,
        name,
        repository,
        access,
        paths,
    )
    .await?
    .into_iter()
    .filter(|(_, decision)| *decision == Decision::Deny)
    .map(|(path, _)| path.clone())
    .collect();
    if denied.is_empty() {
        Ok(())
    } else {
        Err(AccessError::PathsDenied {
            access,
            paths: denied,
        })
    }
}

/// Those of `paths` in `repository` on which `subject` holds `access`, asking the decision port
/// once. A denial leaves its path out; a decision that fails is an error (ADR 0064).
pub(crate) async fn allowed_paths<'p>(
    authorisation: &dyn AuthorisationDecision,
    subject: &Caller,
    organisation: &OrganisationName,
    name: &RepositoryName,
    repository: RepositoryId,
    access: Access,
    paths: impl IntoIterator<Item = &'p Path>,
) -> Result<BTreeSet<Path>, AccessError> {
    Ok(decide_paths(
        authorisation,
        subject,
        organisation,
        name,
        repository,
        access,
        paths,
    )
    .await?
    .into_iter()
    .filter(|(_, decision)| *decision == Decision::Allow)
    .map(|(path, _)| path.clone())
    .collect())
}

/// Requires that `subject` may work in its own draft of the repository `resource`: `write` on it,
/// or, where `under_propose`, `propose` (ADR 0105).
pub(crate) async fn require_drafting(
    authorisation: &dyn AuthorisationDecision,
    under_propose: bool,
    subject: &Caller,
    resource: &Resource,
) -> Result<(), AccessError> {
    if allowed(authorisation, subject, Action::Write, resource).await?
        || (under_propose && allowed(authorisation, subject, Action::Propose, resource).await?)
    {
        Ok(())
    } else {
        Err(AccessError::Denied(Action::Write))
    }
}

/// Requires that `subject` may change every one of `paths` in its own draft of `repository`:
/// `write` on each, or, where `under_propose` and it holds `propose` on the repository, `read` on
/// each, since what it changes there reaches `main` only through someone who may write it
/// (ADR 0105). Names every path denied, with `write`, or with `read` where it holds `propose`.
/// Where its token delegates neither `write` nor, under `propose`, both `propose` and `read`, it
/// is denied however many paths there are, none included (ADR 0102).
pub(crate) async fn require_draft_paths<'p>(
    authorisation: &dyn AuthorisationDecision,
    under_propose: bool,
    subject: &Caller,
    organisation: &OrganisationName,
    name: &RepositoryName,
    repository: RepositoryId,
    paths: impl IntoIterator<Item = &'p Path>,
) -> Result<(), AccessError> {
    if !delegated(subject, Action::Write)
        && !(under_propose
            && delegated(subject, Action::Propose)
            && delegated(subject, Action::Read))
    {
        return Err(AccessError::Denied(Action::Write));
    }
    let unwritable: BTreeSet<Path> = decide_paths(
        authorisation,
        subject,
        organisation,
        name,
        repository,
        Access::Write,
        paths,
    )
    .await?
    .into_iter()
    .filter(|(_, decision)| *decision == Decision::Deny)
    .map(|(path, _)| path.clone())
    .collect();
    if unwritable.is_empty() {
        return Ok(());
    }
    if !under_propose {
        return Err(AccessError::PathsDenied {
            access: Access::Write,
            paths: unwritable,
        });
    }
    let resource = Resource::Repository {
        organisation: organisation.clone(),
        name: name.clone(),
        repository,
    };
    if allowed(authorisation, subject, Action::Propose, &resource).await? {
        require_paths(
            authorisation,
            subject,
            organisation,
            name,
            repository,
            Access::Read,
            &unwritable,
        )
        .await
    } else {
        Err(AccessError::PathsDenied {
            access: Access::Write,
            paths: unwritable,
        })
    }
}
