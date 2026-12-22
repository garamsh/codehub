//! The npm registry (ADR 0097, ADR 0109): what an npm client asks of an organisation's registry.
//! A package belongs to the repository its manifest's `repository` field names, is published as
//! that repository's `image_push` and read as its `image_pull`.

use std::fmt;

use crate::domain::access::principal::Caller;
use crate::domain::registry::package::{
    DistTag, Origin, PackageName, PackageVersion, RepositoryUrlError, TarballDigest,
};
use crate::domain::tenancy::name::{OrganisationName, RepositoryName};
use crate::port::driven::access::authorisation_decision::AuthorisationError;
use crate::port::driven::registry::package_index::{PackageIndexError, PublishedVersion};
use crate::port::driven::registry::package_tarballs::PackageTarballsError;
use crate::port::driven::tenancy::repository_directory::DirectoryError;

/// One version, as a client publishes it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Publication {
    /// The package.
    pub name: PackageName,
    /// The version published.
    pub version: PackageVersion,
    /// The version's manifest, a JSON object without its `dist`.
    pub manifest: String,
    /// The URL of the manifest's `repository` field, as written; `None` where it has none.
    pub repository_url: Option<String>,
    /// The dist-tags to point at the version; `latest` where none is given.
    pub tags: Vec<DistTag>,
    /// The digest the client states the tarball has; `None` where it states none.
    pub integrity: Option<TarballDigest>,
    /// The tarball.
    pub tarball: Vec<u8>,
}

/// A package as a client reads it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Packument {
    /// The package.
    pub name: PackageName,
    /// Its versions, in the order they were published.
    pub versions: Vec<PublishedVersion>,
    /// Its dist-tags, by tag.
    pub tags: Vec<(DistTag, PackageVersion)>,
}

/// What an npm client asks of the registry of `organisation`. A package the caller may not read,
/// one scoped by another organisation, and one whose repository is deleted are answered as one
/// that does not exist.
#[async_trait::async_trait]
pub trait Packages: Send + Sync {
    /// The package `name`.
    ///
    /// # Errors
    ///
    /// [`PackagesError::NotFound`], or the error of a port.
    async fn packument(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PackageName,
    ) -> Result<Packument, PackagesError>;

    /// The tarball of `version` of `name`.
    ///
    /// # Errors
    ///
    /// [`PackagesError::NotFound`], or the error of a port.
    async fn tarball(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PackageName,
        version: &PackageVersion,
    ) -> Result<Vec<u8>, PackagesError>;

    /// Refuses, before the publication is read, a caller who may not publish `name` whatever the
    /// publication says: one outside the name's scope, or one without `image_push` on the
    /// repository the name is bound to. [`Packages::publish`] decides again.
    ///
    /// # Errors
    ///
    /// [`PackagesError::OtherScope`] or [`PackagesError::PublishDenied`], or the error of a port.
    async fn may_publish(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PackageName,
    ) -> Result<(), PackagesError>;

    /// Publishes `publication`, binding its name to the repository its `repository` field names
    /// where nothing has bound it yet. Of two publications of one version, one succeeds.
    ///
    /// # Errors
    ///
    /// The [`PackagesError`] that says what to change, or the error of a port.
    async fn publish(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        publication: Publication,
    ) -> Result<(), PackagesError>;

    /// The dist-tags of `name`, by tag.
    ///
    /// # Errors
    ///
    /// [`PackagesError::NotFound`], or the error of a port.
    async fn dist_tags(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PackageName,
    ) -> Result<Vec<(DistTag, PackageVersion)>, PackagesError>;

    /// Points `tag` of `name` at `version`, as the repository's `image_push`.
    ///
    /// # Errors
    ///
    /// [`PackagesError::NotFound`], [`PackagesError::Denied`], [`PackagesError::NoVersion`], or
    /// the error of a port.
    async fn set_tag(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PackageName,
        tag: &DistTag,
        version: &PackageVersion,
    ) -> Result<(), PackagesError>;

    /// Removes `tag` of `name`, as the repository's `image_push`. `latest` stays.
    ///
    /// # Errors
    ///
    /// [`PackagesError::NotFound`], also where there is no such tag, [`PackagesError::Denied`],
    /// [`PackagesError::Latest`], or the error of a port.
    async fn remove_tag(
        &self,
        caller: &Caller,
        organisation: &OrganisationName,
        name: &PackageName,
        tag: &DistTag,
    ) -> Result<(), PackagesError>;
}

/// Why the registry did not do what was asked.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PackagesError {
    /// There is no such package or version that the caller may read.
    NotFound,
    /// The package's scope is not the organisation whose registry was asked.
    OtherScope,
    /// The manifest has no `repository` field; carries where this server is reached.
    NoRepository(Origin),
    /// The `repository` field names no repository of this server; carries where this server is
    /// reached.
    RepositoryUrl(RepositoryUrlError, Origin),
    /// The `repository` field names a repository of an organisation other than the scope's.
    RepositoryOfOtherOrganisation,
    /// The caller may not publish the package: the repository named does not exist, the caller
    /// does not hold its `image_push`, or the name is bound already to a repository whose
    /// `image_push` the caller does not hold. All read alike, so none tells which, nor whether
    /// the name is bound.
    PublishDenied,
    /// The name belongs to another repository: the one carried where the caller may read it,
    /// `None` where the caller may not, which reads as [`PackagesError::PublishDenied`].
    NameTaken(Option<(OrganisationName, RepositoryName)>),
    /// The version is published already.
    VersionExists,
    /// The publication states no digest of its tarball.
    NoIntegrity,
    /// The tarball's bytes do not have the digest the publication states.
    IntegrityMismatch,
    /// The caller may read the package but not change its tags.
    Denied,
    /// The package has no such version.
    NoVersion,
    /// The tag `latest` cannot be removed.
    Latest,
    /// The directory failed.
    Directory(DirectoryError),
    /// The authorisation decision failed.
    Authorisation(AuthorisationError),
    /// The package rows failed.
    Index(PackageIndexError),
    /// The tarball store failed.
    Tarballs(PackageTarballsError),
}

impl fmt::Display for PackagesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("no such package"),
            Self::OtherScope => f.write_str(
                "the package's scope is not this registry's organisation; publish @<organisation>/<name> \
                 to /v1/npm/<organisation>/",
            ),
            Self::NoRepository(origin) => write!(
                f,
                "package.json has no repository; set it to {origin}/<organisation>/<repository>, \
                 the repository the package belongs to"
            ),
            Self::RepositoryUrl(error, origin) => {
                let wrong = match error {
                    RepositoryUrlError::Scheme => "is not an https:// URL",
                    RepositoryUrlError::Host => "names another server",
                    RepositoryUrlError::Path => "does not end in <organisation>/<repository>",
                };
                write!(
                    f,
                    "package.json's repository {wrong}; set it to \
                     {origin}/<organisation>/<repository>"
                )
            }
            Self::RepositoryOfOtherOrganisation => f.write_str(
                "package.json's repository is in another organisation than the package's scope; \
                 name a repository of the scope's organisation",
            ),
            Self::PublishDenied | Self::NameTaken(None) => f.write_str(
                "you may not publish this package: it needs image_push on the repository \
                 package.json names, and a name already published needs image_push on the \
                 repository it belongs to",
            ),
            Self::NameTaken(Some((organisation, repository))) => write!(
                f,
                "the package belongs to {organisation}/{repository}; set package.json's repository \
                 to it, or choose another name"
            ),
            Self::VersionExists => f.write_str(
                "the version is published already; publish a new version",
            ),
            Self::NoIntegrity => f.write_str("the publication states no sha512 integrity"),
            Self::IntegrityMismatch => {
                f.write_str("the tarball does not have the integrity the publication states")
            }
            Self::Denied => f.write_str("changing a package's tags needs image_push on its repository"),
            Self::NoVersion => f.write_str("the package has no such version"),
            Self::Latest => f.write_str("the tag latest cannot be removed; point it elsewhere"),
            Self::Directory(error) => write!(f, "{error}"),
            Self::Authorisation(error) => write!(f, "{error}"),
            Self::Index(error) => write!(f, "{error}"),
            Self::Tarballs(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for PackagesError {}
