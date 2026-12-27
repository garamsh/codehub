//! The `bundle` subcommands: builds the adapters a bundle needs and runs the export, the import or
//! a backup; and the scheduled backups the worker runs (ADR 0071).

use std::io::Write;
use std::sync::Arc;

use adapter_filesystem::{FilesystemBundleDestination, FilesystemBundleStore};
use adapter_oci_layout::OciBundleFormat;
use adapter_postgres::{
    Database, PostgresBackupSchedule, PostgresChangesetLog, PostgresCommits, PostgresDerivedData,
    PostgresRepositoryDirectory,
};
use adapter_s3::{S3BundleDestination, S3BundleStore, S3ObjectStore};
use app::domain::organisation::bundle::LAYER_LIMIT;
use app::port::driven::organisation::bundle_store::{self, BundleStore};
use app::port::driven::organisation::repository_directory::RepositoryDirectory;
use app::port::driven::store::object_store::ObjectStore;
use app::use_case::organisation::backup_bundle::BackedUp;
use app::use_case::organisation::backups::Backups;
use app::use_case::organisation::export_bundle::Export;
use app::use_case::organisation::import_bundle::Import;

use crate::settings::{
    BackupOptions, BundleBackupOptions, BundleCommand, BundleDestination, BundleDestinationOptions,
    BundleExportOptions, BundleImportOptions, BundleOptions, ObjectOptions,
};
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
