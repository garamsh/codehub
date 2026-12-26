use app::domain::organisation::repository::RepositoryId;
use app::domain::registry::package::{DistTag, PackageName, PackageVersion, TarballDigest};
use app::port::driven::registry::package_index::{
    Package, PackageIndex, PackageIndexError, PublishedVersion,
};
use sqlx::{PgPool, Postgres, Transaction};

use crate::conversion;
use crate::database::Database;
use crate::statements::Statements;

/// The package rows in PostgreSQL. A publication binds the name, records the version and points
/// its tags in one transaction; the keys of `npm_packages` and `npm_versions` make the second of
/// two publications of one name or one version find the first.
pub struct PostgresPackageIndex {
    pool: PgPool,
    statements: Statements,
}

impl PostgresPackageIndex {
    /// The package rows in `database`.
    #[must_use]
    pub fn new(database: &Database) -> Self {
        Self {
            pool: database.pool.clone(),
            statements: database.statements,
        }
    }

    /// The repository `name` is bound to, read in `transaction`.
    async fn bound(
        &self,
        transaction: &mut Transaction<'_, Postgres>,
        name: &PackageName,
    ) -> Result<Option<RepositoryId>, PackageIndexError> {
        self.statements
            .query_scalar::<i64>("select repository from npm_packages where name = $1")
            .bind(name.to_string())
            .fetch_optional(&mut **transaction)
            .await
            .map_err(backend)?
            .map(|id| conversion::repository(id).map_err(PackageIndexError::Backend))
            .transpose()
    }

    /// Points `tag` of `name` at `version` in `transaction`.
    async fn point(
        &self,
        transaction: &mut Transaction<'_, Postgres>,
        name: &PackageName,
        repository: i64,
        tag: &DistTag,
        version: &PackageVersion,
    ) -> Result<(), PackageIndexError> {
        self.statements
            .query(
                "insert into npm_dist_tags (repository, package, tag, version) \
                 values ($1, $2, $3, $4) \
                 on conflict (package, tag) do update set version = excluded.version",
            )
            .bind(repository)
            .bind(name.to_string())
            .bind(tag.as_str())
            .bind(version.as_str())
            .execute(&mut **transaction)
            .await
            .map_err(backend)?;
        Ok(())
    }
}

fn backend(error: impl ToString) -> PackageIndexError {
    PackageIndexError::Backend(error.to_string())
}

fn repository_column(repository: RepositoryId) -> Result<i64, PackageIndexError> {
    conversion::repository_column(repository).map_err(PackageIndexError::Backend)
}

fn digest(bytes: &[u8]) -> Result<TarballDigest, PackageIndexError> {
    let bytes: [u8; 64] = bytes
        .try_into()
        .map_err(|_| backend("a stored digest is not 64 bytes"))?;
    Ok(TarballDigest::from_bytes(bytes))
}

#[async_trait::async_trait]
impl PackageIndex for PostgresPackageIndex {
    async fn repository_of(
        &self,
        name: &PackageName,
    ) -> Result<Option<RepositoryId>, PackageIndexError> {
        self.statements
            .query_scalar::<i64>("select repository from npm_packages where name = $1")
            .bind(name.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?
            .map(|id| conversion::repository(id).map_err(PackageIndexError::Backend))
            .transpose()
    }

    async fn package(&self, name: &PackageName) -> Result<Option<Package>, PackageIndexError> {
        // One snapshot, so the tags point at versions the read holds.
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        self.statements
            .query("set transaction isolation level repeatable read, read only")
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        let Some(repository) = self.bound(&mut transaction, name).await? else {
            return Ok(None);
        };
        let versions = self
            .statements
            .query_as::<(String, String, Vec<u8>, i64)>(
                "select version, manifest, digest, published_at from npm_versions \
                 where package = $1 order by seq",
            )
            .bind(name.to_string())
            .fetch_all(&mut *transaction)
            .await
            .map_err(backend)?
            .into_iter()
            .map(|(version, manifest, bytes, published_at)| {
                Ok(PublishedVersion {
                    version: version.parse().map_err(backend)?,
                    manifest,
                    digest: digest(&bytes)?,
                    published_at,
                })
            })
            .collect::<Result<Vec<_>, PackageIndexError>>()?;
        let tags = self
            .statements
            .query_as::<(String, String)>(
                "select tag, version from npm_dist_tags \
                 where package = $1 order by tag collate \"C\"",
            )
            .bind(name.to_string())
            .fetch_all(&mut *transaction)
            .await
            .map_err(backend)?
            .into_iter()
            .map(|(tag, version)| {
                Ok((
                    tag.parse().map_err(backend)?,
                    version.parse().map_err(backend)?,
                ))
            })
            .collect::<Result<Vec<_>, PackageIndexError>>()?;
        transaction.commit().await.map_err(backend)?;
        Ok(Some(Package {
            repository,
            versions,
            tags,
        }))
    }

    async fn digest_of(
        &self,
        name: &PackageName,
        version: &PackageVersion,
    ) -> Result<Option<(RepositoryId, TarballDigest)>, PackageIndexError> {
        self.statements
            .query_as::<(i64, Vec<u8>)>(
                "select repository, digest from npm_versions where package = $1 and version = $2",
            )
            .bind(name.to_string())
            .bind(version.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(backend)?
            .map(|(repository, bytes)| {
                Ok((
                    conversion::repository(repository).map_err(PackageIndexError::Backend)?,
                    digest(&bytes)?,
                ))
            })
            .transpose()
    }

    async fn publish(
        &self,
        name: &PackageName,
        repository: RepositoryId,
        published: &PublishedVersion,
        tags: &[DistTag],
    ) -> Result<(), PackageIndexError> {
        let id = repository_column(repository)?;
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        // A second binding of a new name waits here for the first to commit or roll back.
        self.statements
            .query(
                "insert into npm_packages (name, repository) values ($1, $2) \
                 on conflict (name) do nothing",
            )
            .bind(name.to_string())
            .bind(id)
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        let bound = self
            .bound(&mut transaction, name)
            .await?
            .ok_or_else(|| backend("the package's row is gone"))?;
        if bound != repository {
            return Err(PackageIndexError::BoundElsewhere(bound));
        }
        let recorded = self
            .statements
            .query(
                "insert into npm_versions \
                     (repository, package, version, manifest, digest, published_at) \
                 values ($1, $2, $3, $4, $5, $6) \
                 on conflict (package, version) do nothing",
            )
            .bind(id)
            .bind(name.to_string())
            .bind(published.version.as_str())
            .bind(&published.manifest)
            .bind(published.digest.as_bytes().as_slice())
            .bind(published.published_at)
            .execute(&mut *transaction)
            .await
            .map_err(backend)?
            .rows_affected();
        if recorded == 0 {
            return Err(PackageIndexError::VersionExists);
        }
        for tag in tags {
            self.point(&mut transaction, name, id, tag, &published.version)
                .await?;
        }
        // The first version is `latest` too, whatever tag it was published under; `latest` is
        // never removed, so only a package's first publication finds it missing.
        self.statements
            .query(
                "insert into npm_dist_tags (repository, package, tag, version) \
                 values ($1, $2, $3, $4) \
                 on conflict (package, tag) do nothing",
            )
            .bind(id)
            .bind(name.to_string())
            .bind(DistTag::latest().as_str())
            .bind(published.version.as_str())
            .execute(&mut *transaction)
            .await
            .map_err(backend)?;
        transaction.commit().await.map_err(backend)
    }

    async fn set_tag(
        &self,
        name: &PackageName,
        repository: RepositoryId,
        tag: &DistTag,
        version: &PackageVersion,
    ) -> Result<(), PackageIndexError> {
        let id = repository_column(repository)?;
        let mut transaction = self.pool.begin().await.map_err(backend)?;
        let held = self
            .statements
            .query_scalar::<i64>(
                "select 1::bigint from npm_versions \
                 where package = $1 and version = $2 and repository = $3 for share",
            )
            .bind(name.to_string())
            .bind(version.as_str())
            .bind(id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(backend)?;
        if held.is_none() {
            return Err(PackageIndexError::NoVersion);
        }
        self.point(&mut transaction, name, id, tag, version).await?;
        transaction.commit().await.map_err(backend)
    }

    async fn remove_tag(
        &self,
        name: &PackageName,
        repository: RepositoryId,
        tag: &DistTag,
    ) -> Result<bool, PackageIndexError> {
        let removed = self
            .statements
            .query("delete from npm_dist_tags where package = $1 and tag = $2 and repository = $3")
            .bind(name.to_string())
            .bind(tag.as_str())
            .bind(repository_column(repository)?)
            .execute(&self.pool)
            .await
            .map_err(backend)?
            .rows_affected();
        Ok(removed > 0)
    }
}
