//! The `bundle` subcommands: builds the adapters a bundle needs and runs the export, the import or
//! a backup; and the scheduled backups the worker runs (ADR 0071).

use std::fmt;
use std::io::Write;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use adapter_filesystem::{FilesystemBundleDestination, FilesystemBundleStore};
use adapter_oci_layout::OciBundleFormat;
use adapter_postgres::{
    Database, PostgresBackupSchedule, PostgresChangesetLog, PostgresCommits, PostgresDerivedData,
    PostgresRepositoryDirectory,
};
use adapter_s3::{S3BundleDestination, S3BundleStore, S3ObjectStore};
use app::domain::organisation::bundle::LAYER_LIMIT;
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::port::driven::organisation::bundle_store::{self, BundleStore};
use app::port::driven::organisation::repository_directory::RepositoryDirectory;
use app::port::driven::store::object_store::ObjectStore;
use app::use_case::organisation::backup_bundle::BackedUp;
use app::use_case::organisation::backup_bundle::INCREMENTS;
use app::use_case::organisation::backups::BackupSettings;
use app::use_case::organisation::backups::Backups;
use app::use_case::organisation::export_bundle::Export;
use app::use_case::organisation::import_bundle::Import;
use clap::{Args, Subcommand};

use crate::postgres::DatabaseOptions;
use crate::redact::REDACTED;
use crate::settings::SECONDS_PER_DAY;
use crate::store::ObjectOptions;
use crate::telemetry::TelemetryOptions;
use crate::{Error, ObjectTimeoutOptions, ServerEnvironment, connect, unix_now};

/// Runs the bundle command.
pub(crate) async fn run(options: &BundleOptions) -> Result<(), Error> {
    match &options.command {
        BundleCommand::Export(options) => export(options).await,
        BundleCommand::Import(options) => import(options).await,
        BundleCommand::Backup(options) => backup(options).await,
    }
}

fn object_store(
    objects: &ObjectOptions,
    timeouts: &ObjectTimeoutOptions,
) -> Result<S3ObjectStore, Error> {
    S3ObjectStore::new(
        &objects.s3_endpoint,
        &objects.s3_region,
        &objects.s3_bucket,
        &objects.s3_access_key,
        &objects.s3_secret_key,
        objects.max_object_size,
        timeouts.object_timeouts(),
    )
    .map_err(Error::ObjectStore)
}

/// The store of the layout at `destination`, an `s3` one reached with its own settings where they
/// are given and the object store's where they are not.
fn bundle_store(
    destination: &BundleDestination,
    options: &BundleDestinationOptions,
    objects: &ObjectOptions,
    timeouts: &ObjectTimeoutOptions,
) -> Result<Box<dyn BundleStore>, Error> {
    Ok(match destination {
        BundleDestination::Directory(path) => Box::new(FilesystemBundleStore::new(path)),
        BundleDestination::Prefix { bucket, prefix } => {
            let [endpoint, region, access_key, secret_key] = s3_settings(options, objects);
            Box::new(
                S3BundleStore::new(
                    endpoint,
                    region,
                    bucket,
                    prefix,
                    access_key,
                    secret_key,
                    timeouts.object_timeouts(),
                )
                .map_err(Error::BundleStore)?,
            )
        }
    })
}

/// The S3 settings of an `s3` layout: its own where they are given, the object store's where not.
fn s3_settings<'a>(
    options: &'a BundleDestinationOptions,
    objects: &'a ObjectOptions,
) -> [&'a str; 4] {
    [
        options
            .bundle_s3_endpoint
            .as_deref()
            .unwrap_or(&objects.s3_endpoint),
        options
            .bundle_s3_region
            .as_deref()
            .unwrap_or(&objects.s3_region),
        options
            .bundle_s3_access_key
            .as_deref()
            .unwrap_or(&objects.s3_access_key),
        options
            .bundle_s3_secret_key
            .as_deref()
            .unwrap_or(&objects.s3_secret_key),
    ]
}

/// The scheduled backups of every repository into `options`' destination; `None` where none is
/// given.
pub(crate) fn backups(
    database: &Database,
    objects: Arc<dyn ObjectStore>,
    options: &BackupOptions,
    object_options: &ObjectOptions,
    timeouts: &ObjectTimeoutOptions,
) -> Result<Option<Backups<ServerEnvironment>>, Error> {
    let Some(destination) = &options.backup_destination else {
        return Ok(None);
    };
    let destination: Arc<dyn bundle_store::BundleDestination> = match destination {
        BundleDestination::Directory(path) => Arc::new(FilesystemBundleDestination::new(path)),
        BundleDestination::Prefix { bucket, prefix } => {
            let [endpoint, region, access_key, secret_key] =
                s3_settings(&options.destination, object_options);
            Arc::new(
                S3BundleDestination::new(
                    endpoint,
                    region,
                    bucket,
                    prefix,
                    access_key,
                    secret_key,
                    timeouts.object_timeouts(),
                )
                .map_err(Error::BundleStore)?,
            )
        }
    };
    Ok(Some(Backups {
        schedule: Arc::new(PostgresBackupSchedule::new(database)),
        destination,
        directory: Arc::new(PostgresRepositoryDirectory::new(database)),
        log: Arc::new(PostgresChangesetLog::new(database)),
        objects,
        format: Arc::new(OciBundleFormat),
        settings: options.settings(env!("CARGO_PKG_VERSION")),
        environment: Arc::new(ServerEnvironment::new("backup")),
    }))
}

async fn backup(options: &BundleBackupOptions) -> Result<(), Error> {
    let deployment = &options.deployment;
    let database = connect(&deployment.database).await?;
    let objects = Arc::new(object_store(&deployment.objects, &deployment.timeouts)?);
    let mut backups = backups(
        &database,
        objects,
        &options.backup,
        &deployment.objects,
        &deployment.timeouts,
    )?
    .ok_or(Error::NoBackupDestination)?;
    // An operator's backup prunes only to a retention given to it: the deployment's may be longer
    // than the default.
    backups.settings.retention = options.backup.given_retention();
    let id = PostgresRepositoryDirectory::new(&database)
        .find_repository(&options.organisation, &options.repository)
        .await
        .map_err(|error| Error::Backup(error.to_string()))?;
    let backed_up = backups
        .back_up(id)
        .await
        .map_err(|error| Error::Backup(error.to_string()))?;
    let outcome = match backed_up {
        Some(BackedUp::Full) => "a full backup",
        Some(BackedUp::Increment) => "an increment",
        Some(BackedUp::Unchanged) => "nothing new",
        None => "nothing: it was deleted meanwhile",
    };
    writeln!(
        std::io::stdout(),
        "backed up {}/{} (repository {}): {outcome}",
        options.organisation,
        options.repository,
        id.value()
    )
    .map_err(Error::Serve)
}

async fn export(options: &BundleExportOptions) -> Result<(), Error> {
    let deployment = &options.deployment;
    let store = bundle_store(
        &options.to,
        &options.destination,
        &deployment.objects,
        &deployment.timeouts,
    )?;
    let database = connect(&deployment.database).await?;
    Export {
        directory: &PostgresRepositoryDirectory::new(&database),
        log: &PostgresChangesetLog::new(&database),
        objects: &object_store(&deployment.objects, &deployment.timeouts)?,
        store: store.as_ref(),
        format: &OciBundleFormat,
        layer_limit: LAYER_LIMIT,
        codehub_version: env!("CARGO_PKG_VERSION"),
    }
    .run(&options.organisation, &options.repository, unix_now())
    .await
    .map_err(Error::Export)
}

async fn import(options: &BundleImportOptions) -> Result<(), Error> {
    let deployment = &options.deployment;
    let store = bundle_store(
        &options.from,
        &options.destination,
        &deployment.objects,
        &deployment.timeouts,
    )?;
    let database = connect(&deployment.database).await?;
    let id = Import {
        directory: &PostgresRepositoryDirectory::new(&database),
        log: &PostgresChangesetLog::new(&database),
        derived: &PostgresDerivedData::new(&database),
        commits: &PostgresCommits::new(&database),
        objects: &object_store(&deployment.objects, &deployment.timeouts)?,
        store: store.as_ref(),
        format: &OciBundleFormat,
    }
    .run(
        &options.organisation,
        &options.repository,
        options.bundle.as_deref(),
    )
    .await
    .map_err(Error::Import)?;
    writeln!(
        std::io::stdout(),
        "imported {}/{} as repository {}",
        options.organisation,
        options.repository,
        id.value()
    )
    .map_err(Error::Serve)
}

/// The options of `bundle`.
#[derive(Args, Debug)]
pub struct BundleOptions {
    /// What to do with a bundle.
    #[command(subcommand)]
    pub(crate) command: BundleCommand,
}

impl BundleOptions {
    /// The logging options of the command.
    pub(crate) fn telemetry(&self) -> &TelemetryOptions {
        match &self.command {
            BundleCommand::Export(options) => &options.deployment.telemetry,
            BundleCommand::Import(options) => &options.deployment.telemetry,
            BundleCommand::Backup(options) => &options.deployment.telemetry,
        }
    }
}

/// The operator's bundle commands (ADR 0071).
#[derive(Subcommand, Debug)]
pub enum BundleCommand {
    /// Write a repository as a full bundle into an OCI image layout.
    Export(BundleExportOptions),
    /// Create a new repository from a bundle in an OCI image layout, in an existing organisation.
    Import(BundleImportOptions),
    /// Back a repository up now into the backup destination, as the worker's schedule does, and
    /// prune its layout.
    Backup(BundleBackupOptions),
}

/// The options of `bundle backup`.
#[derive(Args, Debug)]
pub struct BundleBackupOptions {
    #[command(flatten)]
    pub(crate) deployment: BundleDeploymentOptions,
    /// The organisation of the repository to back up.
    #[arg(long)]
    pub organisation: OrganisationName,
    /// The repository to back up.
    #[arg(long)]
    pub repository: RepositoryName,
    #[command(flatten)]
    pub(crate) backup: Box<BackupOptions>,
}

/// The options of `bundle export`.
#[derive(Args, Debug)]
pub struct BundleExportOptions {
    #[command(flatten)]
    pub(crate) deployment: BundleDeploymentOptions,
    /// The organisation of the repository to export.
    #[arg(long)]
    pub organisation: OrganisationName,
    /// The repository to export.
    #[arg(long)]
    pub repository: RepositoryName,
    /// The layout to write: a directory, or `s3://bucket/prefix`, kept under `bundles/<prefix>`.
    #[arg(long)]
    pub to: BundleDestination,
    #[command(flatten)]
    pub(crate) destination: BundleDestinationOptions,
}

/// The options of `bundle import`.
#[derive(Args, Debug)]
pub struct BundleImportOptions {
    #[command(flatten)]
    pub(crate) deployment: BundleDeploymentOptions,
    /// The layout to read: a directory, or `s3://bucket/prefix`, kept under `bundles/<prefix>`.
    #[arg(long)]
    pub from: BundleDestination,
    /// The organisation the new repository goes in.
    #[arg(long)]
    pub organisation: OrganisationName,
    /// The name of the new repository.
    #[arg(long)]
    pub repository: RepositoryName,
    /// The name of the bundle in the layout; the newest where none is given.
    #[arg(long)]
    pub bundle: Option<String>,
    #[command(flatten)]
    pub(crate) destination: BundleDestinationOptions,
}

/// The deployment a bundle command works on.
#[derive(Args, Debug)]
pub struct BundleDeploymentOptions {
    #[command(flatten)]
    pub(crate) telemetry: TelemetryOptions,
    #[command(flatten)]
    pub(crate) database: DatabaseOptions,
    #[command(flatten)]
    pub(crate) objects: ObjectOptions,
    #[command(flatten)]
    pub(crate) timeouts: ObjectTimeoutOptions,
}

/// How an `s3://` layout is reached where that differs from the object store.
#[derive(Args)]
pub struct BundleDestinationOptions {
    /// The URL of the layout's S3-compatible store; the object store's where not given.
    #[arg(long, env = "CODEHUB_BUNDLE_S3_ENDPOINT")]
    pub bundle_s3_endpoint: Option<String>,
    /// The region of the layout's store; the object store's where not given.
    #[arg(long, env = "CODEHUB_BUNDLE_S3_REGION")]
    pub bundle_s3_region: Option<String>,
    /// The access key of the layout's store; the object store's where not given.
    #[arg(long, env = "CODEHUB_BUNDLE_S3_ACCESS_KEY")]
    pub bundle_s3_access_key: Option<String>,
    /// The secret key of the layout's store; the object store's where not given.
    #[arg(long, env = "CODEHUB_BUNDLE_S3_SECRET_KEY", hide_env_values = true)]
    pub bundle_s3_secret_key: Option<String>,
}

/// Where a bundle layout is.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum BundleDestination {
    /// A directory of the local filesystem.
    Directory(PathBuf),
    /// A prefix of a bucket.
    Prefix {
        /// The bucket.
        bucket: String,
        /// The prefix, empty for the bucket's root.
        prefix: String,
    },
}

impl FromStr for BundleDestination {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let Some(rest) = text.strip_prefix("s3://") else {
            return Ok(Self::Directory(PathBuf::from(text)));
        };
        let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        if bucket.is_empty() {
            return Err("an s3 destination names a bucket: s3://bucket/prefix");
        }
        Ok(Self::Prefix {
            bucket: bucket.to_owned(),
            prefix: prefix.to_owned(),
        })
    }
}

/// The days a backup is kept where no retention is given.
const BACKUP_RETENTION_DAYS: u32 = 30;

/// The scheduled backups of every repository (ADR 0071, point 10), taken only where a destination
/// is given.
#[derive(Args, Debug)]
pub struct BackupOptions {
    /// Where the backups are written: a directory, or `s3://bucket/prefix`, kept under
    /// `bundles/<prefix>`; each repository's layout is `<repository id>/` there. No backup is
    /// taken where none is given.
    #[arg(long, env = "CODEHUB_BACKUP_DESTINATION")]
    pub backup_destination: Option<BundleDestination>,
    /// The hours from one backup of a repository to its next.
    #[arg(
        long,
        env = "CODEHUB_BACKUP_INTERVAL_HOURS",
        default_value_t = 24,
        value_parser = clap::value_parser!(u32).range(1..=8760)
    )]
    pub backup_interval_hours: u32,
    /// How many increments may follow a full backup before the next is full again.
    #[arg(
        long,
        env = "CODEHUB_BACKUP_INCREMENTS",
        default_value_t = INCREMENTS,
        value_parser = clap::value_parser!(u32).range(0..=1000)
    )]
    pub backup_increments: u32,
    /// The days a backup is kept, 30 where none is given; a repository's newest backup is kept
    /// until it is purged. `bundle backup` prunes only where it is given.
    #[arg(
        long,
        env = "CODEHUB_BACKUP_RETENTION_DAYS",
        value_parser = clap::value_parser!(u32).range(1..=36500)
    )]
    pub backup_retention_days: Option<u32>,
    #[command(flatten)]
    pub(crate) destination: BundleDestinationOptions,
}

impl BackupOptions {
    /// The retention given, where one is.
    pub(crate) fn given_retention(&self) -> Option<Duration> {
        self.backup_retention_days
            .map(|days| Duration::from_secs(u64::from(days) * SECONDS_PER_DAY))
    }

    /// What the scheduled backups keep to, written by `codehub_version`: they prune at 30 days
    /// where no retention is given.
    pub(crate) fn settings(&self, codehub_version: &str) -> BackupSettings {
        let days = self.backup_retention_days.unwrap_or(BACKUP_RETENTION_DAYS);
        BackupSettings {
            interval: Duration::from_secs(u64::from(self.backup_interval_hours) * 60 * 60),
            increments: self.backup_increments,
            retention: Some(Duration::from_secs(u64::from(days) * SECONDS_PER_DAY)),
            layer_limit: LAYER_LIMIT,
            codehub_version: codehub_version.to_owned(),
        }
    }
}

impl fmt::Debug for BundleDestinationOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            bundle_s3_endpoint,
            bundle_s3_region,
            bundle_s3_access_key,
            bundle_s3_secret_key,
        } = self;
        f.debug_struct("BundleDestinationOptions")
            .field("bundle_s3_endpoint", bundle_s3_endpoint)
            .field("bundle_s3_region", bundle_s3_region)
            .field("bundle_s3_access_key", bundle_s3_access_key)
            .field(
                "bundle_s3_secret_key",
                &bundle_s3_secret_key.as_ref().map(|_| REDACTED),
            )
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_an_s3_destination_as_a_bucket_and_prefix_and_anything_else_as_a_directory() {
        assert_eq!(
            "s3://backups/codehub/acme".parse(),
            Ok(BundleDestination::Prefix {
                bucket: "backups".to_owned(),
                prefix: "codehub/acme".to_owned(),
            })
        );
        assert_eq!(
            "./layout".parse(),
            Ok(BundleDestination::Directory(PathBuf::from("./layout")))
        );
        assert!("s3:///prefix".parse::<BundleDestination>().is_err());
    }
}
