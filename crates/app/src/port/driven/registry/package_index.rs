//! The rows of npm packages (ADR 0109): each name bound to the repository of its first
//! publication, its published versions and its dist-tags. The tarballs are apart, in
//! [`PackageTarballs`](super::package_tarballs::PackageTarballs).

use std::fmt;

use crate::domain::organisation::repository::RepositoryId;
use crate::domain::registry::package::{DistTag, PackageName, PackageVersion, TarballDigest};

/// One published version.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PublishedVersion {
    /// The version.
    pub version: PackageVersion,
    /// The version's manifest as it was published, a JSON object without its `dist`, which the
    /// server writes on each read.
    pub manifest: String,
    /// The digest of the version's tarball.
    pub digest: TarballDigest,
    /// When it was published, in seconds since 1970-01-01T00:00:00Z.
    pub published_at: i64,
}

/// A package and all it holds.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Package {
    /// The repository the name is bound to.
    pub repository: RepositoryId,
    /// Its versions, in the order they were published.
    pub versions: Vec<PublishedVersion>,
    /// Its dist-tags, by tag.
    pub tags: Vec<(DistTag, PackageVersion)>,
}

/// The packages' rows.
#[async_trait::async_trait]
pub trait PackageIndex: Send + Sync {
    /// The repository `name` is bound to; `None` where no publication bound it.
    ///
    /// # Errors
    ///
    /// [`PackageIndexError::Backend`].
    async fn repository_of(
        &self,
        name: &PackageName,
    ) -> Result<Option<RepositoryId>, PackageIndexError>;

    /// The package `name`; `None` where no publication bound it.
    ///
    /// # Errors
    ///
    /// [`PackageIndexError::Backend`].
    async fn package(&self, name: &PackageName) -> Result<Option<Package>, PackageIndexError>;

    /// The repository of `name` and the digest of its `version`'s tarball; `None` where it has no
    /// such version.
    ///
    /// # Errors
    ///
    /// [`PackageIndexError::Backend`].
    async fn digest_of(
        &self,
        name: &PackageName,
        version: &PackageVersion,
    ) -> Result<Option<(RepositoryId, TarballDigest)>, PackageIndexError>;

    /// Records `published` as a version of `name` in `repository` and points each of `tags` at
    /// it, and `latest` too where the package has no `latest` yet, in one step: binding the name
    /// to `repository` where nothing has bound it yet. Of two publications of one version, one
    /// succeeds.
    ///
    /// # Errors
    ///
    /// [`PackageIndexError::BoundElsewhere`] where the name is bound to another repository,
    /// [`PackageIndexError::VersionExists`] where the version is published already, and
    /// [`PackageIndexError::Backend`]; nothing is recorded then.
    async fn publish(
        &self,
        name: &PackageName,
        repository: RepositoryId,
        published: &PublishedVersion,
        tags: &[DistTag],
    ) -> Result<(), PackageIndexError>;

    /// Points `tag` of `name`, which is bound to `repository`, at `version`.
    ///
    /// # Errors
    ///
    /// [`PackageIndexError::NoVersion`] where the name is not bound to `repository` or has no such
    /// version, and [`PackageIndexError::Backend`].
    async fn set_tag(
        &self,
        name: &PackageName,
        repository: RepositoryId,
        tag: &DistTag,
        version: &PackageVersion,
    ) -> Result<(), PackageIndexError>;

    /// Removes `tag` of `name`, which is bound to `repository`, and says whether it was there.
    ///
    /// # Errors
    ///
    /// [`PackageIndexError::Backend`].
    async fn remove_tag(
        &self,
        name: &PackageName,
        repository: RepositoryId,
        tag: &DistTag,
    ) -> Result<bool, PackageIndexError>;
}

/// Why the package rows did not change, or did not answer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PackageIndexError {
    /// The name is bound to this other repository.
    BoundElsewhere(RepositoryId),
    /// The version is published already.
    VersionExists,
    /// There is no such version, or the name is not the repository's.
    NoVersion,
    /// The backend failed; carries a description.
    Backend(String),
}

impl fmt::Display for PackageIndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BoundElsewhere(repository) => {
                write!(f, "the name belongs to repository {repository}")
            }
            Self::VersionExists => f.write_str("the version is published already"),
            Self::NoVersion => f.write_str("there is no such version"),
            Self::Backend(description) => write!(f, "the package index failed: {description}"),
        }
    }
}

impl std::error::Error for PackageIndexError {}
