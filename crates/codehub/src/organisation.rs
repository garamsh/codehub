//! The settings of the organisation system: where its changes are delivered, and how long
//! what is deleted is kept.

use std::time::Duration;

use app::domain::organisation::deletion::Retention;
use clap::{Args, ValueEnum};
use oauth_client::PinnedCa;

use crate::Error;
use crate::access::{AuthzenClientOptions, AuthzenProfile, ClientAuthentication, select_client};
use crate::settings::{SECONDS_PER_DAY, require};
use crate::signing::read_ca;

/// The default of `--directory-delivery-wait`, in seconds.
const DEFAULT_DELIVERY_WAIT: u64 = 2;

/// The creation wait of a role that answers no creation: its value is never read.
pub(crate) const UNUSED_DELIVERY_WAIT: u64 = DEFAULT_DELIVERY_WAIT;

/// Where repository and organisation changes are delivered (ADR 0044).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum DirectoryChangesMode {
    /// Nowhere: the outbox is still written, and its entries are discarded as they come due.
    None,
    /// garam's `ApplyEntityChanges`, with the organisation's token.
    Garam,
}

/// How long deleted organisations and repositories are kept.
#[derive(Args, Debug)]
pub struct RetentionOptions {
    /// How long, in seconds, a deleted organisation or repository can be undeleted before its
    /// purge is due; a purge is never due sooner than 300 seconds after a deletion (ADR 0072).
    #[arg(long, env = "CODEHUB_DELETION_RETENTION_SECONDS", default_value_t = Retention::DEFAULT_SECONDS)]
    pub deletion_retention_seconds: u64,
}

/// What the purge takes beside what is deleted.
#[derive(Args, Debug)]
pub struct PurgeOptions {
    /// The days an import may record no progress before the repository it left hidden is purged.
    #[arg(
        long,
        env = "CODEHUB_ABANDONED_IMPORT_DAYS",
        default_value_t = 7,
        value_parser = clap::value_parser!(u32).range(1..=36500)
    )]
    pub abandoned_import_days: u32,
}

impl PurgeOptions {
    /// How long an import can record no progress before it is abandoned.
    pub(crate) fn abandoned_import(&self) -> Duration {
        Duration::from_secs(u64::from(self.abandoned_import_days) * SECONDS_PER_DAY)
    }
}

/// Where repository and organisation changes are delivered.
#[derive(Args, Debug)]
pub struct DirectoryOptions {
    /// Where repository and organisation changes are delivered: nowhere (`none`) or to garam's
    /// `ApplyEntityChanges` (`garam`, which needs `--authzen-profile grn`). Every repository change
    /// is written to the outbox either way (ADR 0044).
    #[arg(long, env = "CODEHUB_DIRECTORY_CHANGES", value_enum, default_value_t = DirectoryChangesMode::None)]
    pub directory_changes: DirectoryChangesMode,
    /// The base URL of garam's policy service, which the entity changes are sent to; required with
    /// `--directory-changes garam`.
    #[arg(long, env = "CODEHUB_DIRECTORY_GARAM_URL")]
    pub directory_garam_url: Option<String>,
}

/// How long answering a creation waits for its change.
#[derive(Args, Debug)]
pub struct DeliveryOptions {
    /// How long creating a repository waits for its change to be delivered, in seconds. The
    /// creation is answered once it elapses whether or not the change was delivered.
    #[arg(long, env = "CODEHUB_DIRECTORY_DELIVERY_WAIT", default_value_t = DEFAULT_DELIVERY_WAIT, value_parser = clap::value_parser!(u64).range(..=3600))]
    pub directory_delivery_wait: u64,
}

/// Delivering changes to garam, for the role that delivers and decides nothing.
pub(crate) struct GaramDelivery<'a> {
    pub(crate) token_endpoint: &'a str,
    /// How the token client authenticates, the key file already read.
    pub(crate) authentication: ClientAuthentication,
    /// The only authorities the token endpoint is trusted through, none for the system roots.
    pub(crate) token_ca: Option<PinnedCa>,
    /// The only authorities garam's policy service is trusted through, none for the system roots.
    pub(crate) policy_ca: Option<PinnedCa>,
    pub(crate) url: &'a str,
}

/// Checks the settings the worker delivers changes with, and reads the AuthZEN key file; none
/// where changes go nowhere.
///
/// # Errors
///
/// [`Error::MissingSetting`] where delivering lacks a setting, [`Error::IncompatibleSettings`]
/// where the settings cannot go together, [`Error::KeyFile`] where the key file cannot be read and
/// [`Error::CaFile`] where a CA file cannot be read or holds no certificate.
pub(crate) fn select_delivery<'a>(
    client: &'a AuthzenClientOptions,
    directory: &'a DirectoryOptions,
) -> Result<Option<GaramDelivery<'a>>, Error> {
    if directory.directory_changes == DirectoryChangesMode::None {
        return Ok(None);
    }
    let url = select_garam_url(client, directory)?;
    let (token_endpoint, authentication) = select_client(client)?;
    let token_ca = read_ca(
        client.authzen_token_ca_file.as_ref(),
        "CODEHUB_AUTHZEN_TOKEN_CA_FILE",
    )?;
    let policy_ca = read_ca(client.authzen_ca_file.as_ref(), "CODEHUB_AUTHZEN_CA_FILE")?;
    Ok(Some(GaramDelivery {
        token_endpoint,
        authentication,
        token_ca,
        policy_ca,
        url,
    }))
}

/// The URL changes are delivered to garam at, refused under any profile but `grn`.
pub(crate) fn select_garam_url<'a>(
    client: &AuthzenClientOptions,
    directory: &'a DirectoryOptions,
) -> Result<&'a str, Error> {
    if client.authzen_profile != AuthzenProfile::Grn {
        return Err(garam_needs_grn());
    }
    require(
        &directory.directory_garam_url,
        "--directory-garam-url (CODEHUB_DIRECTORY_GARAM_URL)",
    )
}

/// Delivering changes to garam is refused under any profile but `grn`.
pub(crate) fn garam_needs_grn() -> Error {
    Error::IncompatibleSettings("CODEHUB_DIRECTORY_CHANGES=garam needs CODEHUB_AUTHZEN_PROFILE=grn")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{Cli, Role};
    use crate::test_settings::command_line;

    #[test]
    fn the_worker_checks_what_delivering_to_garam_needs() {
        let parse = |words: &[&str]| {
            let line = command_line(
                &[
                    &[
                        "worker",
                        "--postgres-url=postgres://db.example/codehub",
                        "--s3-endpoint=http://objects.example:9000",
                        "--s3-region=eu-test-1",
                        "--s3-bucket=bucket",
                        "--s3-access-key=access",
                        "--s3-secret-key=secret",
                    ][..],
                    words,
                ]
                .concat(),
            );
            match Cli::try_from_args(line).unwrap().role {
                Role::Worker(options) => options,
                other @ (Role::Api(_)
                | Role::RunnerApi(_)
                | Role::Migrate(_)
                | Role::All(_)
                | Role::Bundle(_)
                | Role::Login(_)
                | Role::LoginInviteAdmin(_)
                | Role::Web(_)
                | Role::Bucket(_)) => {
                    panic!("not the worker role: {other:?}")
                }
            }
        };
        let refusal = |words: &[&str]| {
            let options = parse(words);
            select_delivery(&options.authzen, &options.directory)
                .err()
                .map(|error| error.to_string())
        };
        // Delivering nowhere needs no setting of its own.
        assert_eq!(refusal(&[]), None);
        assert_eq!(
            refusal(&["--directory-changes=garam"]).as_deref(),
            Some("CODEHUB_DIRECTORY_CHANGES=garam needs CODEHUB_AUTHZEN_PROFILE=grn")
        );
        let message =
            refusal(&["--directory-changes=garam", "--authzen-profile=grn"]).unwrap_or_default();
        assert!(message.contains("--directory-garam-url"), "{message}");
    }
}
