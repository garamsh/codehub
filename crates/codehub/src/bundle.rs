//! The `bundle` subcommands: builds the adapters a bundle needs and runs the export or the import
//! (ADR 0071).

use std::io::Write;

use adapter_filesystem::FilesystemBundleStore;
use adapter_oci::OciBundleFormat;
use adapter_postgres::{PostgresChangesetLog, PostgresDerivedData, PostgresRepositoryDirectory};
use adapter_s3::{S3BundleStore, S3ObjectStore};
use app::domain::bundle::LAYER_LIMIT;
use app::port::driven::bundle_store::BundleStore;
use app::use_case::export_bundle::Export;
use app::use_case::import_bundle::Import;
use app::use_case::relay::RelayEnvironment;

use crate::settings::{
    BundleCommand, BundleDestination, BundleDestinationOptions, BundleExportOptions,
    BundleImportOptions, BundleOptions, ObjectOptions,
};
use crate::{Error, ObjectTimeoutOptions, ServerEnvironment, connect};

/// Runs the bundle command.
pub(crate) async fn run(options: &BundleOptions) -> Result<(), Error> {
    match &options.command {
        BundleCommand::Export(options) => export(options).await,
        BundleCommand::Import(options) => import(options).await,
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
        BundleDestination::Prefix { bucket, prefix } => Box::new(
            S3BundleStore::new(
                options
                    .bundle_s3_endpoint
                    .as_deref()
                    .unwrap_or(&objects.s3_endpoint),
                options
                    .bundle_s3_region
                    .as_deref()
                    .unwrap_or(&objects.s3_region),
                bucket,
                prefix,
                options
                    .bundle_s3_access_key
                    .as_deref()
                    .unwrap_or(&objects.s3_access_key),
                options
                    .bundle_s3_secret_key
                    .as_deref()
                    .unwrap_or(&objects.s3_secret_key),
                timeouts.object_timeouts(),
            )
            .map_err(Error::BundleStore)?,
        ),
    })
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
    .run(
        &options.organisation,
        &options.repository,
        ServerEnvironment.now(),
    )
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
