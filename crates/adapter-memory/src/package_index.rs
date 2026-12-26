use std::collections::BTreeMap;
use std::sync::Mutex;

use app::domain::organisation::repository::RepositoryId;
use app::domain::registry::package::{DistTag, PackageName, PackageVersion, TarballDigest};
use app::port::driven::registry::package_index::{
    Package, PackageIndex, PackageIndexError, PublishedVersion,
};

use crate::lock;

/// The package rows in memory, each change made under one lock.
#[derive(Default)]
pub struct MemoryPackageIndex {
    packages: Mutex<BTreeMap<PackageName, Package>>,
}

impl MemoryPackageIndex {
    /// Removes every package of `repository`, as a purge of its rows does.
    pub fn remove_repository(&self, repository: RepositoryId) {
        lock(&self.packages).retain(|_, package| package.repository != repository);
    }
}

#[async_trait::async_trait]
impl PackageIndex for MemoryPackageIndex {
    async fn repository_of(
        &self,
        name: &PackageName,
    ) -> Result<Option<RepositoryId>, PackageIndexError> {
        Ok(lock(&self.packages)
            .get(name)
            .map(|package| package.repository))
    }

    async fn package(&self, name: &PackageName) -> Result<Option<Package>, PackageIndexError> {
        Ok(lock(&self.packages).get(name).cloned())
    }

    async fn digest_of(
        &self,
        name: &PackageName,
        version: &PackageVersion,
    ) -> Result<Option<(RepositoryId, TarballDigest)>, PackageIndexError> {
        Ok(lock(&self.packages).get(name).and_then(|package| {
            package
                .versions
                .iter()
                .find(|published| published.version == *version)
                .map(|published| (package.repository, published.digest))
        }))
    }

    async fn publish(
        &self,
        name: &PackageName,
        repository: RepositoryId,
        published: &PublishedVersion,
        tags: &[DistTag],
    ) -> Result<(), PackageIndexError> {
        let mut packages = lock(&self.packages);
        let package = packages.entry(name.clone()).or_insert_with(|| Package {
            repository,
            versions: Vec::new(),
            tags: Vec::new(),
        });
        if package.repository != repository {
            return Err(PackageIndexError::BoundElsewhere(package.repository));
        }
        if package
            .versions
            .iter()
            .any(|held| held.version == published.version)
        {
            return Err(PackageIndexError::VersionExists);
        }
        package.versions.push(published.clone());
        for tag in tags {
            point(package, tag, &published.version);
        }
        // The first version is `latest` too, whatever tag it was published under.
        let latest = DistTag::latest();
        if !package.tags.iter().any(|(held, _)| *held == latest) {
            point(package, &latest, &published.version);
        }
        Ok(())
    }

    async fn set_tag(
        &self,
        name: &PackageName,
        repository: RepositoryId,
        tag: &DistTag,
        version: &PackageVersion,
    ) -> Result<(), PackageIndexError> {
        let mut packages = lock(&self.packages);
        let package = packages
            .get_mut(name)
            .filter(|package| package.repository == repository)
            .filter(|package| package.versions.iter().any(|held| held.version == *version))
            .ok_or(PackageIndexError::NoVersion)?;
        point(package, tag, version);
        Ok(())
    }

    async fn remove_tag(
        &self,
        name: &PackageName,
        repository: RepositoryId,
        tag: &DistTag,
    ) -> Result<bool, PackageIndexError> {
        let mut packages = lock(&self.packages);
        let Some(package) = packages
            .get_mut(name)
            .filter(|package| package.repository == repository)
        else {
            return Ok(false);
        };
        let held = package.tags.len();
        package.tags.retain(|(kept, _)| kept != tag);
        Ok(package.tags.len() < held)
    }
}

/// Points `tag` of `package` at `version`, keeping the tags in order.
fn point(package: &mut Package, tag: &DistTag, version: &PackageVersion) {
    package.tags.retain(|(kept, _)| kept != tag);
    package.tags.push((tag.clone(), version.clone()));
    package.tags.sort();
}
