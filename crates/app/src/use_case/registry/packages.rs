//! The npm registry driving port, served by the directory, the authorisation decision, the
//! package rows and the tarball store it is given (ADR 0097, ADR 0109).

use std::sync::Arc;

use crate::domain::organisation::name::OrganisationName;
use crate::domain::organisation::principal::Caller;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::registry::package::{
    DistTag, NamedRepository, Origin, PackageName, PackageVersion, TarballDigest,
};
use crate::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, Decision, Resource,
};
use crate::port::driven::organisation::repository_directory::{
    DirectoryError, RepositoryDirectory,
};
use crate::port::driven::registry::package_index::{
    PackageIndex, PackageIndexError, PublishedVersion,
};
use crate::port::driven::registry::package_tarballs::{PackageTarballs, PackageTarballsError};
use crate::port::driving::registry::packages::{Packages, PackagesError, Packument, Publication};
use crate::use_case::organisation::{decide, decide_all};

/// The driven ports the registry is built over.
pub struct PackagesAdapters {
    /// Looks repositories up.
    pub directory: Arc<dyn RepositoryDirectory>,
    /// Says what callers may do.
    pub authorisation: Arc<dyn AuthorisationDecision>,
    /// The packages' rows.
    pub index: Arc<dyn PackageIndex>,
    /// The packages' tarballs.
    pub tarballs: Arc<dyn PackageTarballs>,
}

/// The repositories asked about in one decision request while looking for one the caller may
/// publish to.
const DECIDED_AT_ONCE: usize = 32;

/// The npm registries of every organisation.
pub struct PackagesService {
    directory: Arc<dyn RepositoryDirectory>,
    authorisation: Arc<dyn AuthorisationDecision>,
    index: Arc<dyn PackageIndex>,
    tarballs: Arc<dyn PackageTarballs>,
    origin: Origin,
    now: fn() -> i64,
}

impl PackagesService {
    /// The registries over `adapters`, of the server reached at `origin`, which a package's
    /// `repository` field names, reading the time in seconds since 1970-01-01T00:00:00Z from
    /// `now`.
    pub fn new(adapters: PackagesAdapters, origin: Origin, now: fn() -> i64) -> Self {
        let PackagesAdapters {
            directory,
            authorisation,
            index,
            tarballs,
        } = adapters;
        Self {
            directory,
            authorisation,
            index,
            tarballs,
            origin,
            now,
        }
    }

    /// Whether `caller` may take `action` on `resource`.
    async fn allowed(
        &self,
        caller: &Caller,
        action: Action,
        resource: &Resource,
    ) -> Result<bool, PackagesError> {
        let decision = decide(&*self.authorisation, caller, action, resource)
            .await
            .map_err(PackagesError::Authorisation)?;
        Ok(decision == Decision::Allow)
    }

    /// The repository `repository` as a resource; `None` where it is deleted or gone.
    async fn resource(&self, repository: RepositoryId) -> Result<Option<Resource>, PackagesError> {
        let names = self
            .directory
            .names_of(repository)
            .await
            .map_err(PackagesError::Directory)?;
        Ok(names.map(|(organisation, name)| Resource::Repository {
            organisation,
            name,
            repository,
        }))
    }

    /// The repository of `name` as a resource, where the registry of `organisation` serves it,
    /// its repository is not deleted and `caller` may read it.
    async fn visible(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PackageName,
    ) -> Result<(RepositoryId, Resource), PackagesError> {
        if name.organisation() != organisation {
            return Err(PackagesError::NotFound);
        }
        let repository = self
            .index
            .repository_of(name)
            .await
            .map_err(PackagesError::Index)?
            .ok_or(PackagesError::NotFound)?;
        let resource = self
            .resource(repository)
            .await?
            .ok_or(PackagesError::NotFound)?;
        if self.allowed(caller, Action::ImagePull, &resource).await? {
            Ok((repository, resource))
        } else {
            Err(PackagesError::NotFound)
        }
    }

    /// The repository of `name` where `caller` may change its tags.
    async fn writable(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PackageName,
    ) -> Result<RepositoryId, PackagesError> {
        let (repository, resource) = self.visible(caller, organisation, name).await?;
        if !self.allowed(caller, Action::ImagePush, &resource).await? {
            return Err(PackagesError::Denied);
        }
        Ok(repository)
    }

    /// What a caller is told of the repository `bound` that holds a name it asked to publish: its
    /// names where it may read it, nothing otherwise.
    async fn taken(&self, caller: &Caller, bound: RepositoryId) -> PackagesError {
        let named = match self.resource(bound).await {
            Ok(Some(resource)) => match self.allowed(caller, Action::ImagePull, &resource).await {
                Ok(true) => match resource {
                    Resource::Repository {
                        organisation, name, ..
                    } => Some((organisation, name)),
                    Resource::Organisation(_)
                    | Resource::Path { .. }
                    | Resource::Contents { .. } => None,
                },
                Ok(false) => None,
                Err(error) => return error,
            },
            Ok(None) => None,
            Err(error) => return error,
        };
        PackagesError::NameTaken(named)
    }
}

#[async_trait::async_trait]
impl Packages for PackagesService {
    async fn may_publish(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
    ) -> Result<(), PackagesError> {
        let repositories = self
            .directory
            .repositories_of(organisation)
            .await
            .map_err(PackagesError::Directory)?;
        for repositories in repositories.chunks(DECIDED_AT_ONCE) {
            let resources: Vec<Resource> = repositories
                .iter()
                .map(|(name, repository)| Resource::Repository {
                    organisation: organisation.clone(),
                    name: name.clone(),
                    repository: *repository,
                })
                .collect();
            let decisions = decide_all(&*self.authorisation, caller, Action::ImagePush, &resources)
                .await
                .map_err(PackagesError::Authorisation)?;
            if decisions.contains(&Decision::Allow) {
                return Ok(());
            }
        }
        Err(PackagesError::PublishDenied)
    }

    async fn packument(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PackageName,
    ) -> Result<Packument, PackagesError> {
        self.visible(caller, organisation, name).await?;
        let package = self
            .index
            .package(name)
            .await
            .map_err(PackagesError::Index)?
            .ok_or(PackagesError::NotFound)?;
        Ok(Packument {
            name: name.clone(),
            versions: package.versions,
            tags: package.tags,
        })
    }

    async fn tarball(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PackageName,
        version: &PackageVersion,
    ) -> Result<Vec<u8>, PackagesError> {
        let (visible, _) = self.visible(caller, organisation, name).await?;
        let (repository, digest) = self
            .index
            .digest_of(name, version)
            .await
            .map_err(PackagesError::Index)?
            .ok_or(PackagesError::NotFound)?;
        if repository != visible {
            return Err(PackagesError::NotFound);
        }
        self.tarballs
            .get(repository, &digest)
            .await
            .map_err(|error| match error {
                PackageTarballsError::NotFound => PackagesError::NotFound,
                error @ PackageTarballsError::Backend(_) => PackagesError::Tarballs(error),
            })
    }

    async fn publish(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        publication: Publication,
    ) -> Result<(), PackagesError> {
        let Publication {
            name,
            version,
            manifest,
            repository_url,
            tags,
            integrity,
            tarball,
        } = publication;
        if name.organisation() != organisation {
            return Err(PackagesError::OtherScope);
        }
        let url = repository_url.ok_or_else(|| PackagesError::NoRepository(self.origin.clone()))?;
        let named = NamedRepository::of_url(&url, &self.origin)
            .map_err(|error| PackagesError::RepositoryUrl(error, self.origin.clone()))?;
        if &named.organisation != organisation {
            return Err(PackagesError::RepositoryOfOtherOrganisation);
        }
        let repository = match self
            .directory
            .find_repository(&named.organisation, &named.repository)
            .await
        {
            Ok(repository) => repository,
            Err(
                DirectoryError::OrganisationNotFound(_) | DirectoryError::RepositoryNotFound(..),
            ) => {
                return Err(PackagesError::PublishDenied);
            }
            Err(error) => return Err(PackagesError::Directory(error)),
        };
        let resource = Resource::Repository {
            organisation: named.organisation.clone(),
            name: named.repository.clone(),
            repository,
        };
        if !self.allowed(caller, Action::ImagePush, &resource).await? {
            return Err(PackagesError::PublishDenied);
        }
        let stated = integrity.ok_or(PackagesError::NoIntegrity)?;
        let digest = TarballDigest::of(&tarball);
        if digest != stated {
            return Err(PackagesError::IntegrityMismatch);
        }
        // A name another repository holds is refused before its tarball is written; the rows
        // below decide again, in the step that binds it.
        let bound = self
            .index
            .repository_of(&name)
            .await
            .map_err(PackagesError::Index)?;
        if let Some(bound) = bound.filter(|bound| *bound != repository) {
            return Err(self.taken(caller, bound).await);
        }
        // The tarball goes first, under its digest: a publication that loses the race for the
        // version leaves bytes no row names, which the repository's purge removes.
        self.tarballs
            .put(repository, &digest, tarball)
            .await
            .map_err(PackagesError::Tarballs)?;
        let tags = if tags.is_empty() {
            vec![DistTag::latest()]
        } else {
            tags
        };
        let published = PublishedVersion {
            version,
            manifest,
            digest,
            published_at: (self.now)(),
        };
        match self
            .index
            .publish(&name, repository, &published, &tags)
            .await
        {
            Ok(()) => Ok(()),
            Err(PackageIndexError::BoundElsewhere(bound)) => Err(self.taken(caller, bound).await),
            Err(PackageIndexError::VersionExists) => Err(PackagesError::VersionExists),
            Err(error @ (PackageIndexError::NoVersion | PackageIndexError::Backend(_))) => {
                Err(PackagesError::Index(error))
            }
        }
    }

    async fn dist_tags(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PackageName,
    ) -> Result<Vec<(DistTag, PackageVersion)>, PackagesError> {
        self.packument(caller, organisation, name)
            .await
            .map(|packument| packument.tags)
    }

    async fn set_tag(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PackageName,
        tag: &DistTag,
        version: &PackageVersion,
    ) -> Result<(), PackagesError> {
        let repository = self.writable(caller, organisation, name).await?;
        self.index
            .set_tag(name, repository, tag, version)
            .await
            .map_err(|error| match error {
                PackageIndexError::NoVersion => PackagesError::NoVersion,
                error @ (PackageIndexError::BoundElsewhere(_)
                | PackageIndexError::VersionExists
                | PackageIndexError::Backend(_)) => PackagesError::Index(error),
            })
    }

    async fn remove_tag(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PackageName,
        tag: &DistTag,
    ) -> Result<(), PackagesError> {
        let repository = self.writable(caller, organisation, name).await?;
        if *tag == DistTag::latest() {
            return Err(PackagesError::Latest);
        }
        let removed = self
            .index
            .remove_tag(name, repository, tag)
            .await
            .map_err(PackagesError::Index)?;
        if removed {
            Ok(())
        } else {
            Err(PackagesError::NotFound)
        }
    }
}
