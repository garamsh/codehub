//! The server's settings, gathered: the command and its roles, the options each role takes and the
//! selection that calls each part's. The settings of one system or concern are beside what uses
//! them.
//!
//! A role takes the groups of settings it uses and no others, so a flag a role does not use is
//! refused by the parser and absent from its `--help` (ADR 0052).

use std::ffi::OsString;

use app::use_case::organisation::administration::Administration;
use clap::{Args, Parser, Subcommand};

use crate::access::{
    Authorisation, AuthorisationMode, AuthorisationOptions, AuthzenClientOptions, AuthzenProfile,
    IdentityMode, IdentityOptions, select_identity,
};
use crate::bundle::{BackupOptions, BundleOptions};
use crate::checks::{
    JobTokenMode, JobTokenOptions, OwedChecksOptions, RunnerOptions, RunnerRegistrationOptions,
    SealerMode, SecretsOptions, check_runner_lease,
};
use crate::ledger::LandingOptions;
use crate::listen::ListenOptions;
use crate::login_role::{
    LoginInviteAdminOptions, LoginMigrationOptions, LoginOptions, LoginRoleOptions,
};
use crate::mtls::{RunnerMtlsOptions, SpiffeOptions};
use crate::organisation::{
    DeliveryOptions, DirectoryChangesMode, DirectoryOptions, PurgeOptions, RetentionOptions,
    garam_needs_grn,
};
use crate::overload::{ObjectTimeoutOptions, OverloadOptions, TimingOptions};
use crate::postgres::{DatabaseOptions, MigrationOptions, ReplicaOptions};
use crate::signing::SignerKind;
use crate::store::{BucketOptions, CollectionOptions, ObjectOptions, PublicObjectOptions};
use crate::telemetry::{BacklogOptions, TelemetryOptions};
use crate::web::{WebClientAuth, WebOptions, WebRoleOptions};
use crate::workspaces::ExpiryOptions;
use crate::{Error, ImageRemovalOptions, NpmOptions, RegistryOptions};

pub(crate) const SECONDS_PER_DAY: u64 = 24 * 60 * 60;

/// The server: one binary, one role per process (ADR 0052). A command line that names no role is
/// the `all` role, so `codehub` alone runs as it always did.
#[derive(Parser, Debug)]
#[command(version, about = "The codehub server")]
pub struct Cli {
    /// The role this process runs.
    #[command(subcommand)]
    pub role: Role,
}

impl Cli {
    /// Parses the command line `args` holds, the first being the program's name, taking the role
    /// `all` where none is named.
    ///
    /// # Errors
    ///
    /// The parser's error, which prints as its usage message.
    pub fn try_from_args<I>(args: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = OsString>,
    {
        Self::try_from_args_in(args, |variable| std::env::var_os(variable).is_some())
    }

    /// [`Self::try_from_args`] in an environment where `is_set` tells which variables are set.
    ///
    /// # Errors
    ///
    /// The parser's error, and an error naming a setting the server no longer takes where `args`
    /// or the environment gives one.
    pub fn try_from_args_in<I>(args: I, is_set: impl Fn(&str) -> bool) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = OsString>,
    {
        let args = with_default_role(args);
        if let Some(message) = removed_setting(&args, is_set) {
            return Err(clap::Error::raw(
                clap::error::ErrorKind::UnknownArgument,
                format!("{message}\n"),
            ));
        }
        Self::try_parse_from(args)
    }

    /// Parses the process's command line, printing the message and exiting where it is refused,
    /// and where help or the version is asked for.
    #[must_use]
    pub fn from_args() -> Self {
        Self::try_from_args(std::env::args_os()).unwrap_or_else(|error| error.exit())
    }
}

/// A setting the server no longer takes, with what takes its place. Given, it is refused by name
/// at start rather than passed over, since a deployment that still names one meant something by it.
struct Removed {
    flag: &'static str,
    variable: &'static str,
    instead: &'static str,
}

/// The settings the server no longer takes (ADR 0124).
const REMOVED: &[Removed] = &[Removed {
    flag: "--authzen-client-secret",
    variable: "CODEHUB_AUTHZEN_CLIENT_SECRET",
    instead: "the AuthZEN client authenticates by a signed assertion alone, its key given by \
              CODEHUB_AUTHZEN_KEY_FILE or CODEHUB_AUTHZEN_SIGNER=transit",
}];

/// The message refusing the first setting of [`REMOVED`] that `args` gives as an option or the
/// environment as a variable `is_set` says is set; none where neither gives one.
fn removed_setting(args: &[OsString], is_set: impl Fn(&str) -> bool) -> Option<String> {
    REMOVED.iter().find_map(|removed| {
        let named = args.iter().any(|arg| {
            arg.to_str().is_some_and(|arg| {
                arg == removed.flag
                    || arg
                        .strip_prefix(removed.flag)
                        .is_some_and(|rest| rest.starts_with('='))
            })
        });
        (named || is_set(removed.variable)).then(|| {
            format!(
                "{} ({}) is no longer a setting: {}; remove it",
                removed.flag, removed.variable, removed.instead
            )
        })
    })
}

/// `args` with the role `all` inserted after the program's name where the next argument is an
/// option other than the help and version flags, or there is none.
fn with_default_role<I>(args: I) -> Vec<OsString>
where
    I: IntoIterator<Item = OsString>,
{
    let mut args: Vec<_> = args.into_iter().collect();
    let names_no_role = args.get(1).is_none_or(|first| {
        let first = first.to_string_lossy();
        first.starts_with('-') && !matches!(&*first, "-h" | "--help" | "-V" | "--version")
    });
    if names_no_role && !args.is_empty() {
        args.insert(1, "all".into());
    }
    args
}

/// What one process of the server does.
#[derive(Subcommand, Debug)]
pub enum Role {
    /// Serve the `/v1` user and agent API, except `/v1/runner/` and `/v1/job/`.
    Api(ApiOptions),
    /// Serve `/v1/runner/` (claim, heartbeat, result and release) and the job API, `/v1/job/`.
    RunnerApi(RunnerApiOptions),
    /// Run the background work: deliver the directory outbox and queue owed checks.
    Worker(WorkerOptions),
    /// Apply the database migrations and exit.
    Migrate(MigrateOptions),
    /// Migrate, then run every role in this process.
    All(AllOptions),
    /// Export a repository as a bundle, or import one, and exit.
    Bundle(BundleOptions),
    /// Serve the login module's OpenID Connect provider and pages on its own address and database
    /// connection (ADR 0108).
    Login(LoginRoleOptions),
    /// Invite an admin to the login module, print the link that accepts the invitation once within
    /// an hour, and exit.
    LoginInviteAdmin(LoginInviteAdminOptions),
    /// Serve the web screens and sign people in, on its own address, as a guest of `/v1` with no
    /// database (ADR 0127).
    Web(WebRoleOptions),
    /// Mark the object store as this installation's, and exit.
    Bucket(BucketOptions),
}

/// The options of `api`.
#[derive(Args, Debug)]
pub struct ApiOptions {
    #[command(flatten)]
    pub(crate) telemetry: TelemetryOptions,
    #[command(flatten)]
    pub(crate) listen: ListenOptions,
    #[command(flatten)]
    pub(crate) database: DatabaseOptions,
    #[command(flatten)]
    pub(crate) objects: ObjectOptions,
    #[command(flatten)]
    pub(crate) public_objects: PublicObjectOptions,
    #[command(flatten)]
    pub(crate) replica: ReplicaOptions,
    #[command(flatten)]
    pub(crate) identity: IdentityOptions,
    #[command(flatten)]
    pub(crate) authorisation: AuthorisationOptions,
    #[command(flatten)]
    pub(crate) authzen: AuthzenClientOptions,
    #[command(flatten)]
    pub(crate) secrets: SecretsOptions,
    #[command(flatten)]
    pub(crate) job_tokens: JobTokenOptions,
    #[command(flatten)]
    pub(crate) landing: LandingOptions,
    #[command(flatten)]
    pub(crate) retention: RetentionOptions,
    #[command(flatten)]
    pub(crate) directory: DirectoryOptions,
    #[command(flatten)]
    pub(crate) runner_registration: RunnerRegistrationOptions,
    #[command(flatten)]
    pub(crate) delivery: DeliveryOptions,
    #[command(flatten)]
    pub(crate) registry: RegistryOptions,
    #[command(flatten)]
    pub(crate) npm: NpmOptions,
    #[command(flatten)]
    pub(crate) overload: OverloadOptions,
    #[command(flatten)]
    pub(crate) expiry: ExpiryOptions,
    #[command(flatten)]
    pub(crate) timing: TimingOptions,
}

/// The options of `runner-api`.
#[derive(Args, Debug)]
pub struct RunnerApiOptions {
    #[command(flatten)]
    pub(crate) telemetry: TelemetryOptions,
    #[command(flatten)]
    pub(crate) listen: ListenOptions,
    #[command(flatten)]
    pub(crate) database: DatabaseOptions,
    #[command(flatten)]
    pub(crate) objects: ObjectOptions,
    #[command(flatten)]
    pub(crate) replica: ReplicaOptions,
    #[command(flatten)]
    pub(crate) identity: IdentityOptions,
    #[command(flatten)]
    pub(crate) authorisation: AuthorisationOptions,
    #[command(flatten)]
    pub(crate) authzen: AuthzenClientOptions,
    #[command(flatten)]
    pub(crate) secrets: SecretsOptions,
    #[command(flatten)]
    pub(crate) job_tokens: JobTokenOptions,
    #[command(flatten)]
    pub(crate) landing: LandingOptions,
    #[command(flatten)]
    pub(crate) runner: RunnerOptions,
    #[command(flatten)]
    pub(crate) runner_mtls: Box<RunnerMtlsOptions>,
    #[command(flatten)]
    pub(crate) overload: OverloadOptions,
    #[command(flatten)]
    pub(crate) timing: TimingOptions,
}

/// The options of `worker`.
#[derive(Args, Debug)]
pub struct WorkerOptions {
    #[command(flatten)]
    pub(crate) telemetry: TelemetryOptions,
    #[command(flatten)]
    pub(crate) backlog: BacklogOptions,
    #[command(flatten)]
    pub(crate) listen: ListenOptions,
    #[command(flatten)]
    pub(crate) database: DatabaseOptions,
    #[command(flatten)]
    pub(crate) objects: ObjectOptions,
    #[command(flatten)]
    pub(crate) object_timeouts: ObjectTimeoutOptions,
    #[command(flatten)]
    pub(crate) landing: LandingOptions,
    #[command(flatten)]
    pub(crate) owed_checks: OwedChecksOptions,
    #[command(flatten)]
    pub(crate) authzen: AuthzenClientOptions,
    #[command(flatten)]
    pub(crate) directory: DirectoryOptions,
    #[command(flatten)]
    pub(crate) expiry: ExpiryOptions,
    #[command(flatten)]
    pub(crate) retention: RetentionOptions,
    #[command(flatten)]
    pub(crate) purge: PurgeOptions,
    #[command(flatten)]
    pub(crate) backup: Box<BackupOptions>,
    #[command(flatten)]
    pub(crate) collection: CollectionOptions,
    #[command(flatten)]
    pub(crate) registry: RegistryOptions,
    #[command(flatten)]
    pub(crate) image_removal: ImageRemovalOptions,
    #[command(flatten)]
    pub(crate) spiffe: SpiffeOptions,
    #[command(flatten)]
    pub(crate) timing: TimingOptions,
}

/// The options of `migrate`.
#[derive(Args, Debug)]
pub struct MigrateOptions {
    #[command(flatten)]
    pub(crate) telemetry: TelemetryOptions,
    #[command(flatten)]
    pub(crate) database: DatabaseOptions,
    #[command(flatten)]
    pub(crate) migration: MigrationOptions,
    #[command(flatten)]
    pub(crate) login: LoginMigrationOptions,
}

/// The options of `all`, which is every option there is.
#[derive(Args, Debug)]
pub struct AllOptions {
    #[command(flatten)]
    pub(crate) telemetry: TelemetryOptions,
    #[command(flatten)]
    pub(crate) backlog: BacklogOptions,
    #[command(flatten)]
    pub(crate) listen: ListenOptions,
    #[command(flatten)]
    pub(crate) database: DatabaseOptions,
    #[command(flatten)]
    pub(crate) migration: MigrationOptions,
    #[command(flatten)]
    pub(crate) login: Box<LoginOptions>,
    #[command(flatten)]
    pub(crate) web: Box<WebOptions>,
    #[command(flatten)]
    pub(crate) objects: ObjectOptions,
    #[command(flatten)]
    pub(crate) public_objects: PublicObjectOptions,
    #[command(flatten)]
    pub(crate) replica: ReplicaOptions,
    #[command(flatten)]
    pub(crate) identity: IdentityOptions,
    #[command(flatten)]
    pub(crate) authorisation: AuthorisationOptions,
    #[command(flatten)]
    pub(crate) authzen: AuthzenClientOptions,
    #[command(flatten)]
    pub(crate) secrets: SecretsOptions,
    #[command(flatten)]
    pub(crate) job_tokens: JobTokenOptions,
    #[command(flatten)]
    pub(crate) landing: LandingOptions,
    #[command(flatten)]
    pub(crate) owed_checks: OwedChecksOptions,
    #[command(flatten)]
    pub(crate) runner: RunnerOptions,
    #[command(flatten)]
    pub(crate) runner_mtls: Box<RunnerMtlsOptions>,
    #[command(flatten)]
    pub(crate) retention: RetentionOptions,
    #[command(flatten)]
    pub(crate) directory: DirectoryOptions,
    #[command(flatten)]
    pub(crate) runner_registration: RunnerRegistrationOptions,
    #[command(flatten)]
    pub(crate) delivery: DeliveryOptions,
    #[command(flatten)]
    pub(crate) registry: RegistryOptions,
    #[command(flatten)]
    pub(crate) npm: NpmOptions,
    #[command(flatten)]
    pub(crate) purge: PurgeOptions,
    #[command(flatten)]
    pub(crate) backup: Box<BackupOptions>,
    #[command(flatten)]
    pub(crate) collection: CollectionOptions,
    #[command(flatten)]
    pub(crate) image_removal: ImageRemovalOptions,
    #[command(flatten)]
    pub(crate) overload: OverloadOptions,
    #[command(flatten)]
    pub(crate) expiry: ExpiryOptions,
    #[command(flatten)]
    pub(crate) timing: TimingOptions,
}

/// The settings of a serving role after every check: what each mode needs, given, and the modes
/// that go together. The composition site builds adapters from it and decides nothing more.
pub(crate) struct Selection<'a> {
    /// The identity verification to build.
    pub(crate) identity: IdentityMode<'a>,
    /// The authorisation decision to build.
    pub(crate) authorisation: AuthorisationMode<'a>,
    /// Who administers members, which the authorisation decision selects.
    pub(crate) administration: Administration,
    /// What seals job secrets.
    pub(crate) sealer: SealerMode,
    /// How check jobs' identity tokens are issued; none where they are off.
    pub(crate) job_tokens: Option<JobTokenMode>,
}

/// The groups of settings a role that serves callers is checked over.
pub(crate) struct Serving<'a> {
    pub(crate) identity: &'a IdentityOptions,
    pub(crate) authorisation: &'a AuthorisationOptions,
    pub(crate) client: &'a AuthzenClientOptions,
    /// How job secrets are sealed.
    pub(crate) secrets: &'a SecretsOptions,
    /// How check jobs' identity tokens are issued.
    pub(crate) job_tokens: &'a JobTokenOptions,
    /// The registry's token endpoint, none for a role that serves none.
    pub(crate) registry: Option<&'a RegistryOptions>,
    /// Where changes are delivered, none for a role that delivers none.
    pub(crate) directory: Option<&'a DirectoryOptions>,
    /// The runner settings, none for a role that serves no runner.
    pub(crate) runner: Option<&'a RunnerOptions>,
    /// The runner API over SPIFFE mTLS, none for a role that serves no runner.
    pub(crate) runner_mtls: Option<&'a RunnerMtlsOptions>,
    /// The login module's settings, none for a role that runs no login module.
    pub(crate) login: Option<&'a LoginOptions>,
    /// The web role's settings, none for a role that runs no web role.
    pub(crate) web: Option<&'a WebOptions>,
}

impl<'a> Serving<'a> {
    /// Checks the settings against each other and against the modes selected, and reads the
    /// AuthZEN key file where the selected authentication names one.
    ///
    /// The `grn` profile speaks to a decision point that binds each token to an organisation
    /// (ADR 0043), so it needs the AuthZEN adapter, whose `private-key-jwt` client is one per
    /// organisation (ADR 0042), and so does delivering changes to garam.
    ///
    /// # Errors
    ///
    /// [`Error::RunnerLease`] where the lease does not exceed the heartbeat interval,
    /// [`Error::MissingSetting`] where a selected mode lacks a setting,
    /// [`Error::IncompatibleSettings`] where settings cannot go together and
    /// [`Error::KeyFile`] where the key file cannot be read and [`Error::CaFile`] where a CA file
    /// cannot be read or holds no certificate.
    pub(crate) fn select(&self) -> Result<Selection<'a>, Error> {
        if let Some(runner) = self.runner {
            check_runner_lease(runner)?;
        }
        self.refuse_a_shared_transit_key()?;
        let identity = select_identity(self.identity)?;
        let (authorisation, administration) = match self.authorisation.authorisation {
            Authorisation::Postgres => {
                if self.client.authzen_profile == AuthzenProfile::Grn {
                    return Err(Error::IncompatibleSettings(
                        "CODEHUB_AUTHZEN_PROFILE=grn needs CODEHUB_AUTHORISATION=authzen",
                    ));
                }
                if self.directory.is_some_and(|directory| {
                    directory.directory_changes == DirectoryChangesMode::Garam
                }) {
                    return Err(garam_needs_grn());
                }
                (AuthorisationMode::Postgres, Administration::BuiltIn)
            }
            Authorisation::Authzen => (
                AuthorisationMode::Authzen(Box::new(self.select_authzen()?)),
                Administration::External,
            ),
        };
        Ok(Selection {
            identity,
            authorisation,
            administration,
            sealer: self.select_sealer()?,
            job_tokens: self.select_job_tokens()?,
        })
    }

    /// Refuses one Transit key signing for two of the AuthZEN client, the registry's tokens, the
    /// job identity tokens and the web role's client: they share the Transit mount, so one name
    /// is one key, and a leak of it would mint the tokens of both (ADR 0068, ADR 0122). A key
    /// counts where its signer is `transit` and the role signs with it.
    fn refuse_a_shared_transit_key(&self) -> Result<(), Error> {
        // The refusal naming the settings of two signers that name one key.
        macro_rules! shared {
            ($one:literal, $other:literal) => {
                concat!(
                    $one,
                    " and ",
                    $other,
                    " name the same Transit key; each signer has a key of its own"
                )
            };
        }
        let authzen = (self.client.authzen_signer == SignerKind::Transit)
            .then_some(self.client.authzen_transit_key.as_deref())
            .flatten();
        let registry = self
            .registry
            .filter(|registry| registry.registry_signer == SignerKind::Transit)
            .map(|registry| registry.registry_transit_key.as_str());
        let job = (self.job_tokens.job_token_issuer.is_some()
            && self.job_tokens.job_token_signer == SignerKind::Transit)
            .then_some(self.job_tokens.job_token_transit_key.as_str());
        let web = self
            .web
            .filter(|web| {
                web.is_set()
                    && web.web_client_auth == WebClientAuth::PrivateKeyJwt
                    && web.web_client_signer == Some(SignerKind::Transit)
            })
            .map(WebOptions::client_transit_key);
        let pairs = [
            (
                authzen,
                registry,
                shared!(
                    "CODEHUB_AUTHZEN_TRANSIT_KEY",
                    "CODEHUB_REGISTRY_TRANSIT_KEY"
                ),
            ),
            (
                authzen,
                job,
                shared!(
                    "CODEHUB_AUTHZEN_TRANSIT_KEY",
                    "CODEHUB_JOB_TOKEN_TRANSIT_KEY"
                ),
            ),
            (
                registry,
                job,
                shared!(
                    "CODEHUB_REGISTRY_TRANSIT_KEY",
                    "CODEHUB_JOB_TOKEN_TRANSIT_KEY"
                ),
            ),
            (
                authzen,
                web,
                shared!(
                    "CODEHUB_AUTHZEN_TRANSIT_KEY",
                    "CODEHUB_WEB_CLIENT_TRANSIT_KEY"
                ),
            ),
            (
                registry,
                web,
                shared!(
                    "CODEHUB_REGISTRY_TRANSIT_KEY",
                    "CODEHUB_WEB_CLIENT_TRANSIT_KEY"
                ),
            ),
            (
                job,
                web,
                shared!(
                    "CODEHUB_JOB_TOKEN_TRANSIT_KEY",
                    "CODEHUB_WEB_CLIENT_TRANSIT_KEY"
                ),
            ),
        ];
        match pairs
            .into_iter()
            .find(|(one, other, _)| one.is_some() && one == other)
        {
            Some((_, _, refusal)) => Err(Error::IncompatibleSettings(refusal)),
            None => Ok(()),
        }
    }
}

impl AllOptions {
    /// The groups of settings the role is checked over.
    pub(crate) fn serving(&self) -> Serving<'_> {
        Serving {
            identity: &self.identity,
            authorisation: &self.authorisation,
            client: &self.authzen,
            secrets: &self.secrets,
            job_tokens: &self.job_tokens,
            registry: Some(&self.registry),
            directory: Some(&self.directory),
            runner: Some(&self.runner),
            runner_mtls: Some(&self.runner_mtls),
            login: Some(self.login.as_ref()),
            web: Some(self.web.as_ref()),
        }
    }
}

impl ApiOptions {
    /// The groups of settings the role is checked over.
    pub(crate) fn serving(&self) -> Serving<'_> {
        Serving {
            identity: &self.identity,
            authorisation: &self.authorisation,
            client: &self.authzen,
            secrets: &self.secrets,
            job_tokens: &self.job_tokens,
            registry: Some(&self.registry),
            directory: Some(&self.directory),
            runner: None,
            runner_mtls: None,
            login: None,
            web: None,
        }
    }
}

impl RunnerApiOptions {
    /// The groups of settings the role is checked over.
    pub(crate) fn serving(&self) -> Serving<'_> {
        Serving {
            identity: &self.identity,
            authorisation: &self.authorisation,
            client: &self.authzen,
            secrets: &self.secrets,
            job_tokens: &self.job_tokens,
            registry: None,
            directory: None,
            runner: Some(&self.runner),
            runner_mtls: Some(&self.runner_mtls),
            login: None,
            web: None,
        }
    }
}

/// The value of an optional setting a mode needs, or [`Error::MissingSetting`] naming `setting`.
pub(crate) fn require<'a>(
    value: &'a Option<String>,
    setting: &'static str,
) -> Result<&'a str, Error> {
    value.as_deref().ok_or(Error::MissingSetting(setting))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::Identity;
    use crate::test_settings::{
        Change, api_line, command_line, config, grn, refusal, refused_in, transit,
    };
    use clap::CommandFactory;

    #[test]
    fn takes_the_all_role_where_the_command_line_names_none() {
        let with = |words: &[&str]| {
            with_default_role(command_line(words))
                .iter()
                .skip(1)
                .map(|word| word.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(with(&[]), ["all"]);
        // A flag's value that is a role's name is a value, not a role.
        assert_eq!(with(&["--identity", "api"]), ["all", "--identity", "api"]);
        assert_eq!(
            with(&["--listen=127.0.0.1:1"]),
            ["all", "--listen=127.0.0.1:1"]
        );
        // A role, the help and the version are left as they are.
        assert_eq!(
            with(&["api", "--listen=127.0.0.1:1"]),
            ["api", "--listen=127.0.0.1:1"]
        );
        assert_eq!(with(&["--help"]), ["--help"]);
        assert_eq!(with(&["-h"]), ["-h"]);
        assert_eq!(with(&["--version"]), ["--version"]);
        assert_eq!(with(&["-V"]), ["-V"]);
        assert_eq!(with(&["help", "api"]), ["help", "api"]);
    }

    /// The long names of the options `role` takes, sorted.
    fn options_of(role: &str) -> Vec<String> {
        let command = Cli::command();
        let role = command.find_subcommand(role).unwrap();
        let mut names: Vec<String> = role
            .get_arguments()
            .filter_map(|argument| argument.get_long())
            .filter(|name| !matches!(*name, "help" | "version"))
            .map(str::to_owned)
            .collect();
        names.sort();
        names
    }

    #[test]
    fn each_role_takes_the_options_it_uses_and_no_others() {
        let all = options_of("all");
        assert_eq!(all.len(), 150, "{all:?}");
        let without = |role: &str, left_out: &[&str]| {
            let taken = options_of(role);
            let expected: Vec<String> = all
                .iter()
                .filter(|name| !left_out.contains(&name.as_str()))
                .cloned()
                .collect();
            assert_eq!(taken, expected, "{role}");
        };
        let identity_settings = [
            "identity",
            "oidc-issuer",
            "oidc-audience",
            "jwks-min-refetch-seconds",
            "introspection-endpoint",
            "introspection-client-id",
            "introspection-client-secret",
            "introspection-issuer",
            "introspection-audience",
        ];
        let decision_settings = [
            "authorisation",
            "authzen-url",
            "authzen-evaluations",
            "authzen-answer-limit-seconds",
        ];
        let runner_settings = [
            "runner-claim-hold",
            "runner-heartbeat-interval",
            "runner-lease",
            "runner-mtls-listen",
            "runner-mtls-only",
            "spiffe-trust-domain",
        ];
        // The SVID: the runner API's mTLS listener presents it, and the purge to zot.
        let svid = ["spiffe-certificate", "spiffe-key", "spiffe-bundle"];
        let directory_settings = ["directory-changes", "directory-garam-url"];
        let runner_registration = ["runner-spiffe-orgs"];
        let creation_wait = ["directory-delivery-wait"];
        let registry_settings = [
            "registry-issuer",
            "registry-service",
            "registry-signer",
            "registry-key-file",
            "registry-key-id",
            "registry-transit-key",
        ];
        let purge = [
            "abandoned-import-days",
            "registry-url",
            "registry-spiffe-id",
        ];
        let npm = ["public-url", "npm-publish-limit", "npm-publish-concurrency"];
        let expiry = ["workspace-idle-days"];
        let retention = ["deletion-retention-seconds"];
        let replica = ["postgres-read-url"];
        let public_objects = [
            "s3-public-endpoint",
            "s3-public-access-key",
            "s3-public-secret-key",
        ];
        let migration = ["postgres-migrate-url"];
        let backlog = ["backlog-interval"];
        let overload_settings = [
            "rate-limit-per-second",
            "rate-limit-burst",
            "accept-rate-per-second",
            "accept-rate-burst",
            "rate-limit-scope",
            "max-body-size",
            "request-timeout-seconds",
            "max-in-flight",
            "file-registration-concurrency",
            "identity-timeout-seconds",
        ];
        let owed_checks = ["owed-checks-grace-seconds"];
        let backup = [
            "backup-destination",
            "backup-interval-hours",
            "backup-increments",
            "backup-retention-days",
            "bundle-s3-endpoint",
            "bundle-s3-region",
            "bundle-s3-access-key",
            "bundle-s3-secret-key",
        ];
        let collection = [
            "collection-enabled",
            "collection-interval-hours",
            "collection-grace-days",
        ];
        let login = [
            "login-listen",
            "login-issuer",
            "login-audience",
            "login-postgres-url",
            "login-postgres-pool-size",
            "login-key-file",
            "login-key-id",
            "login-introspection-client-id",
            "login-introspection-client-secret",
            "login-access-token-lifetime",
            "login-request-timeout-seconds",
            "login-max-in-flight",
            "login-trusted-proxies",
            "login-web-redirect-uris",
        ];
        let web = [
            "web-listen",
            "web-public-url",
            "web-api-url",
            "web-root",
            "web-issuer",
            "web-client-id",
            "web-client-auth",
            "web-client-signer",
            "web-client-key-file",
            "web-client-key-id",
            "web-client-transit-key",
            "web-scope",
            "web-resource",
            "web-audience",
            "web-sealer",
            "web-key-file",
            "web-transit-key",
            "web-session-lifetime-seconds",
            "web-garam-url",
        ];
        let secrets = ["secrets-sealer", "secrets-key-file", "secrets-transit-key"];
        let job_tokens = [
            "job-token-issuer",
            "job-token-audience",
            "job-token-lifetime-seconds",
            "job-token-signer",
            "job-token-key-file",
            "job-token-transit-key",
        ];
        let concat = |parts: &[&[&'static str]]| -> Vec<&'static str> {
            parts.iter().flat_map(|part| part.iter().copied()).collect()
        };
        without(
            "api",
            &concat(&[
                &runner_settings,
                &svid,
                &backlog,
                &migration,
                &owed_checks,
                &purge,
                &backup,
                &collection,
                &login,
                &web,
            ]),
        );
        without(
            "runner-api",
            &concat(&[
                &directory_settings,
                &runner_registration,
                &creation_wait,
                &registry_settings,
                &purge,
                &npm,
                &expiry,
                &retention,
                &backlog,
                &migration,
                &owed_checks,
                &backup,
                &collection,
                &login,
                &web,
                &public_objects,
            ]),
        );
        without(
            "worker",
            &concat(&[
                &identity_settings,
                &decision_settings,
                &runner_settings,
                &runner_registration,
                &creation_wait,
                &overload_settings,
                &replica,
                &migration,
                &login,
                &web,
                &secrets,
                &job_tokens,
                &npm,
                &public_objects,
            ]),
        );
        assert_eq!(
            options_of("migrate"),
            [
                "log-filter",
                "log-format",
                "login-issuer",
                "postgres-acquire-timeout",
                "postgres-migrate-url",
                "postgres-pool-size",
                "postgres-statement-cache",
                "postgres-statement-timeout",
                "postgres-url"
            ]
        );
        let mut login_role: Vec<&str> = ["log-filter", "log-format"]
            .into_iter()
            .chain(login)
            .collect();
        login_role.sort_unstable();
        assert_eq!(options_of("login"), login_role);
        assert_eq!(
            options_of("login-invite-admin"),
            [
                "log-filter",
                "log-format",
                "login-issuer",
                "login-postgres-url",
                "name"
            ]
        );
        let transit = [
            "transit-addr",
            "transit-mount",
            "transit-auth-path",
            "transit-role",
            "transit-token-file",
            "transit-ca-file",
        ];
        let mut web_role: Vec<&str> = ["log-filter", "log-format", "metrics-listen"]
            .into_iter()
            .chain(web)
            .chain(transit)
            .collect();
        web_role.sort_unstable();
        assert_eq!(options_of("web"), web_role);
    }

    #[test]
    fn a_role_refuses_an_option_it_does_not_use_and_takes_it_where_it_does() {
        let database = "--postgres-url=postgres://db.example/codehub";
        let refused = |role: &str, option: &str| {
            Cli::try_from_args(command_line(&[role, database, option]))
                .err()
                .map(|error| error.kind())
        };
        // Each control is a role that does take the option, parsed the same way.
        let controls = |role: &str, option: &str| {
            let mut words = vec![role, database, option];
            let required = [
                "--s3-endpoint=http://objects.example:9000",
                "--s3-region=eu-test-1",
                "--s3-bucket=bucket",
                "--s3-access-key=access",
                "--s3-secret-key=secret",
                "--oidc-issuer=http://issuer.example",
                "--oidc-audience=audience",
            ];
            if role != "migrate" {
                words.extend(
                    required
                        .into_iter()
                        .filter(|word| role != "worker" || word.starts_with("--s3-"))
                        .filter(|word| word.split('=').next() != option.split('=').next()),
                );
            }
            Cli::try_from_args(command_line(&words)).is_ok()
        };
        assert_eq!(
            refused("migrate", "--listen=127.0.0.1:1"),
            Some(clap::error::ErrorKind::UnknownArgument)
        );
        assert!(controls("worker", "--listen=127.0.0.1:1"));
        assert_eq!(
            refused("worker", "--oidc-audience=audience"),
            Some(clap::error::ErrorKind::UnknownArgument)
        );
        assert!(controls("api", "--oidc-audience=audience"));
        assert_eq!(
            refused("api", "--runner-lease=9"),
            Some(clap::error::ErrorKind::UnknownArgument)
        );
        assert!(controls("runner-api", "--runner-lease=9"));
        assert_eq!(
            refused("runner-api", "--directory-changes=none"),
            Some(clap::error::ErrorKind::UnknownArgument)
        );
        assert!(controls("api", "--directory-changes=none"));
        assert_eq!(
            refused("runner-api", "--s3-public-endpoint=https://objects.example"),
            Some(clap::error::ErrorKind::UnknownArgument)
        );
        assert!(controls(
            "api",
            "--s3-public-endpoint=https://objects.example"
        ));
    }

    #[test]
    fn refuses_the_removed_authzen_client_secret_by_name_as_an_option_or_a_variable() {
        let named = "--authzen-client-secret (CODEHUB_AUTHZEN_CLIENT_SECRET) is no longer a \
                     setting";
        for (case, extra, set) in [
            (
                "the option",
                &["--authzen-client-secret", "s3cr3t"][..],
                None,
            ),
            (
                "the option with =",
                &["--authzen-client-secret=s3cr3t"][..],
                None,
            ),
            (
                "the variable",
                &[][..],
                Some("CODEHUB_AUTHZEN_CLIENT_SECRET"),
            ),
        ] {
            let message = refused_in(api_line(extra), set);
            assert!(message.contains(named), "{case}: {message}");
            assert!(!message.contains("s3cr3t"), "{case}: the value is repeated");
        }
        // The control: the same command line parses beside another variable of the client.
        assert_eq!(
            refused_in(api_line(&[]), Some("CODEHUB_AUTHZEN_CLIENT_ID")),
            ""
        );
    }

    #[test]
    fn debug_output_hides_the_secrets_and_keeps_the_rest() {
        let shown = format!(
            "{:?}",
            config("postgres://dbuser:pg-secret-value@db.example:5432/codehub")
        );
        assert!(!shown.contains("s3-secret-value"), "{shown}");
        assert!(!shown.contains("public-secret-value"), "{shown}");
        assert!(!shown.contains("pg-secret-value"), "{shown}");
        assert!(!shown.contains("introspection-secret-value"), "{shown}");
        assert!(!shown.contains("replica-secret-value"), "{shown}");
        assert!(!shown.contains("migrate-secret-value"), "{shown}");
        assert!(!shown.contains("bundle-secret-value"), "{shown}");
        assert!(!shown.contains("login-secret-value"), "{shown}");
        assert!(!shown.contains("login-introspection-secret"), "{shown}");
        assert!(shown.contains("introspection-client-visible"), "{shown}");
        assert!(shown.contains("authzen-client-visible"), "{shown}");
        assert!(shown.contains("bucket-visible"), "{shown}");
        assert!(shown.contains("access-visible"), "{shown}");
        assert!(shown.contains("public-access-visible"), "{shown}");
        assert!(
            shown.contains("postgres://dbuser:<redacted>@db.example:5432/codehub"),
            "{shown}"
        );
    }

    #[test]
    fn debug_output_redacts_a_password_query_parameter_and_keeps_a_url_without_one() {
        let with_parameter = format!(
            "{:?}",
            config("postgres://db.example/codehub?sslmode=require&password=qp-secret")
        );
        assert!(!with_parameter.contains("qp-secret"), "{with_parameter}");
        assert!(
            with_parameter
                .contains("postgres://db.example/codehub?sslmode=require&password=<redacted>"),
            "{with_parameter}"
        );
        let without = format!("{:?}", config("postgres://db.example/codehub"));
        assert!(
            without.contains("postgres://db.example/codehub"),
            "{without}"
        );
        assert!(!without.contains("<redacted>@db.example"), "{without}");
    }

    #[test]
    fn names_the_setting_a_selected_mode_lacks() {
        assert_eq!(refusal(|_| {}), None);
        assert_eq!(refusal(grn), None);
        let cases: [(&str, Change, &str); 13] = [
            (
                "oidc issuer",
                |config| {
                    config.identity.identity = Identity::Oidc;
                    config.identity.oidc_issuer = None;
                },
                "--oidc-issuer (CODEHUB_OIDC_ISSUER)",
            ),
            (
                "oidc audience",
                |config| {
                    config.identity.identity = Identity::Oidc;
                    config.identity.oidc_audience = None;
                },
                "--oidc-audience (CODEHUB_OIDC_AUDIENCE)",
            ),
            (
                "introspection client secret",
                |config| config.identity.introspection_client_secret = None,
                "--introspection-client-secret (CODEHUB_INTROSPECTION_CLIENT_SECRET)",
            ),
            (
                "introspection client id",
                |config| config.identity.introspection_client_id = None,
                "--introspection-client-id (CODEHUB_INTROSPECTION_CLIENT_ID)",
            ),
            (
                "introspection issuer",
                |config| config.identity.introspection_issuer = None,
                "--introspection-issuer (CODEHUB_INTROSPECTION_ISSUER)",
            ),
            (
                "introspection audience",
                |config| config.identity.introspection_audience = None,
                "--introspection-audience (CODEHUB_INTROSPECTION_AUDIENCE)",
            ),
            (
                "authzen url",
                |config| config.authorisation.authzen_url = None,
                "--authzen-url (CODEHUB_AUTHZEN_URL)",
            ),
            (
                "authzen token endpoint",
                |config| config.authzen.authzen_token_endpoint = None,
                "--authzen-token-endpoint (CODEHUB_AUTHZEN_TOKEN_ENDPOINT)",
            ),
            (
                "authzen client id",
                |config| config.authzen.authzen_client_id = None,
                "--authzen-client-id (CODEHUB_AUTHZEN_CLIENT_ID)",
            ),
            (
                "authzen key file under the plain profile",
                |config| config.authzen.authzen_key_file = None,
                "--authzen-key-file (CODEHUB_AUTHZEN_KEY_FILE)",
            ),
            (
                "authzen key file",
                |config| {
                    grn(config);
                    config.authzen.authzen_key_file = None;
                },
                "--authzen-key-file (CODEHUB_AUTHZEN_KEY_FILE)",
            ),
            (
                "authzen issuer",
                |config| {
                    grn(config);
                    config.authzen.authzen_issuer = None;
                },
                "--authzen-issuer (CODEHUB_AUTHZEN_ISSUER)",
            ),
            (
                "garam url",
                |config| {
                    grn(config);
                    config.directory.directory_garam_url = None;
                },
                "--directory-garam-url (CODEHUB_DIRECTORY_GARAM_URL)",
            ),
        ];
        for (case, change, setting) in cases {
            let message = refusal(change).unwrap_or_default();
            assert!(message.contains(setting), "{case}: {message}");
        }
    }

    #[test]
    fn leaves_settings_of_a_mode_that_is_not_selected_unchecked() {
        assert_eq!(
            refusal(|config| {
                config.authorisation.authorisation = Authorisation::Postgres;
                config.authorisation.authzen_url = None;
                config.authzen.authzen_key_file = None;
            }),
            None
        );
        assert_eq!(
            refusal(|config| {
                config.identity.identity = Identity::Oidc;
                config.identity.introspection_endpoint = None;
            }),
            None
        );
    }

    #[test]
    fn refuses_settings_that_cannot_go_together_and_accepts_the_grn_profile_beside_them() {
        assert_eq!(refusal(grn), None);
        let cases: [(&str, Change, &str); 3] = [
            (
                "grn with built-in authorisation",
                |config| {
                    grn(config);
                    config.authorisation.authorisation = Authorisation::Postgres;
                },
                "CODEHUB_AUTHZEN_PROFILE=grn needs CODEHUB_AUTHORISATION=authzen",
            ),
            (
                "garam under the plain profile",
                |config| {
                    grn(config);
                    config.authzen.authzen_profile = AuthzenProfile::Plain;
                },
                "CODEHUB_DIRECTORY_CHANGES=garam needs CODEHUB_AUTHZEN_PROFILE=grn",
            ),
            (
                "garam with built-in authorisation",
                |config| {
                    config.authorisation.authorisation = Authorisation::Postgres;
                    config.directory.directory_changes = DirectoryChangesMode::Garam;
                },
                "CODEHUB_DIRECTORY_CHANGES=garam needs CODEHUB_AUTHZEN_PROFILE=grn",
            ),
        ];
        for (case, change, expected) in cases {
            assert_eq!(refusal(change).as_deref(), Some(expected), "{case}");
        }
    }

    #[test]
    fn refuses_one_transit_key_for_two_signers_and_takes_three_of_their_own() {
        let named = |authzen: &str, registry: &str, job: &str| {
            let (authzen, registry, job) =
                (authzen.to_owned(), registry.to_owned(), job.to_owned());
            refusal(move |config| {
                transit(config);
                config.authzen.authzen_transit_key = Some(authzen);
                config.registry.registry_signer = SignerKind::Transit;
                config.registry.registry_transit_key = registry;
                config.job_tokens.job_token_issuer = Some("https://codehub.example".to_owned());
                config.job_tokens.job_token_audience = Some("sts.example".to_owned());
                config.job_tokens.job_token_signer = SignerKind::Transit;
                config.job_tokens.job_token_transit_key = job;
            })
        };
        // The control: three keys of their own start.
        assert_eq!(
            named("codehub-authzen", "codehub-registry", "codehub-job"),
            None
        );
        for (authzen, registry, job, first, second) in [
            (
                "shared",
                "shared",
                "codehub-job",
                "CODEHUB_AUTHZEN_TRANSIT_KEY",
                "CODEHUB_REGISTRY_TRANSIT_KEY",
            ),
            (
                "shared",
                "codehub-registry",
                "shared",
                "CODEHUB_AUTHZEN_TRANSIT_KEY",
                "CODEHUB_JOB_TOKEN_TRANSIT_KEY",
            ),
            (
                "codehub-authzen",
                "shared",
                "shared",
                "CODEHUB_REGISTRY_TRANSIT_KEY",
                "CODEHUB_JOB_TOKEN_TRANSIT_KEY",
            ),
        ] {
            assert_eq!(
                named(authzen, registry, job),
                Some(format!(
                    "{first} and {second} name the same Transit key; each signer has a key of its \
                     own"
                )),
                "{first} and {second}"
            );
        }
        // A Transit key's name counts only where its signer is `transit`: the registry signs
        // with a file here, so its unused name is not compared.
        assert_eq!(
            refusal(|config| {
                transit(config);
                config.registry.registry_transit_key = "codehub-authzen".to_owned();
            }),
            None
        );
    }

    #[test]
    fn refuses_the_web_clients_transit_key_where_another_signer_of_the_role_names_it() {
        let named = |key: &str, public_url: Option<&str>| {
            let (key, public_url) = (key.to_owned(), public_url.map(str::to_owned));
            refusal(move |config| {
                transit(config);
                config.web.web_public_url = public_url;
                config.web.web_client_auth = crate::web::WebClientAuth::PrivateKeyJwt;
                config.web.web_client_signer = Some(SignerKind::Transit);
                config.web.web_client_transit_key = Some(key);
            })
        };
        let on = Some("https://codehub.example");
        // The control: a key of its own starts.
        assert_eq!(named("codehub-web-client", on), None);
        assert_eq!(
            named("codehub-authzen", on),
            Some(
                "CODEHUB_AUTHZEN_TRANSIT_KEY and CODEHUB_WEB_CLIENT_TRANSIT_KEY name the same \
                 Transit key; each signer has a key of its own"
                    .to_owned()
            )
        );
        // Where `all` runs no web role, its client signs nothing, so its key is not compared.
        assert_eq!(named("codehub-authzen", None), None);
    }
}
