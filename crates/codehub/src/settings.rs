//! The server's settings: the flags and variables of each role, the checks that a mode's settings
//! are given and go together, and the redaction of secrets where they are printed.
//!
//! A role takes the groups of settings it uses and no others, so a flag a role does not use is
//! refused by the parser and absent from its `--help` (ADR 0052).

use std::ffi::OsString;
use std::fmt;
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use app::domain::organisation::bundle::LAYER_LIMIT;
use app::domain::organisation::deletion::Retention;
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::organisation::spiffe::SpiffeGrants;
use app::port::driven::organisation::authorisation_decision::{MAX_OUTSIDE_LIMIT, OUTSIDE_LIMIT};
use app::port::driving::store::file_refusal::DEFAULT_MAX_FILE_SIZE;
use app::use_case::ledger::landing_attempts::LandingAttempts;
use app::use_case::organisation::administration::Administration;
use app::use_case::organisation::backup_bundle::INCREMENTS;
use app::use_case::organisation::backups::BackupSettings;
use app::use_case::store::collection::CollectionSettings;
use clap::{Args, Parser, Subcommand, ValueEnum};
use jwt_signer::TransitSettings;
use oauth_client::PinnedCa;

use crate::login_role::{
    LoginInviteAdminOptions, LoginMigrationOptions, LoginOptions, LoginRoleOptions,
};
use crate::overload::{ObjectTimeoutOptions, OverloadOptions, TimingOptions};
use crate::postgres::{MigrationOptions, PostgresSettings, ReplicaOptions};
use crate::telemetry::{BacklogOptions, TelemetryOptions};
use crate::web::{WebClientAuth, WebOptions, WebRoleOptions};
use crate::{Error, ImageRemovalOptions, NpmOptions, RegistryOptions};

/// The default of `--runner-claim-hold`, in seconds.
const DEFAULT_CLAIM_HOLD: u64 = 30;

/// The default of `--runner-heartbeat-interval`, in seconds.
const DEFAULT_HEARTBEAT_INTERVAL: NonZeroU32 = NonZeroU32::MIN.saturating_add(4);

/// The default of `--runner-lease`, in seconds.
const DEFAULT_LEASE: NonZeroU32 = NonZeroU32::MIN.saturating_add(29);

/// The default of `--workspace-idle-days`.
const DEFAULT_WORKSPACE_IDLE_DAYS: u32 = 30;

/// The most `--workspace-idle-days` takes: a century, far inside what the store can date.
const MAX_WORKSPACE_IDLE_DAYS: i64 = 36_500;

const SECONDS_PER_DAY: u64 = 24 * 60 * 60;

/// The default of `--directory-delivery-wait`, in seconds.
const DEFAULT_DELIVERY_WAIT: u64 = 2;

/// The default of `--authzen-client-id` in the `grn` profile: codehub's installation in an
/// organisation, the principal garam knows it by (ADR 0070).
const GARAM_CLIENT_ID_TEMPLATE: &str = "grn:{organisation}/iam/installation/codehub";

/// The runner settings of a role that serves no runner: its values are never read.
pub(crate) const UNUSED_RUNNER: RunnerOptions = RunnerOptions {
    runner_claim_hold: DEFAULT_CLAIM_HOLD,
    runner_heartbeat_interval: DEFAULT_HEARTBEAT_INTERVAL,
    runner_lease: DEFAULT_LEASE,
};

/// The creation wait of a role that answers no creation: its value is never read.
pub(crate) const UNUSED_DELIVERY_WAIT: u64 = DEFAULT_DELIVERY_WAIT;

/// How the server verifies the token a caller presents.
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum Identity {
    /// An OpenID Connect JWT, verified offline against the issuer's keys.
    Oidc,
    /// RFC 7662 introspection, asking the issuer on every request.
    Introspection,
}

/// Who decides what a caller may do, and so who administers members.
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum Authorisation {
    /// Grants kept and evaluated in PostgreSQL; codehub administers members.
    Postgres,
    /// An AuthZEN 1.0 decision point; members are administered outside codehub (ADR 0030).
    Authzen,
}

/// What the AuthZEN adapter sends: the names of its decision point (ADR 0043).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum AuthzenProfile {
    /// codehub's own names for subjects, actions and resources.
    Plain,
    /// garam's names: GRNs for subjects and resources, `codehub:` actions.
    Grn,
}

/// How the AuthZEN adapter authenticates to the token endpoint (ADR 0042): by a signed assertion
/// alone, since codehub keeps no shared secret for it (ADR 0124).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum AuthzenClientAuthentication {
    /// A signed assertion (`private_key_jwt`), one client and token per organisation.
    PrivateKeyJwt,
}

/// Where a key that signs is held (ADR 0068).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum SignerKind {
    /// A PEM PKCS#8 key in a file.
    File,
    /// A key in OpenBao Transit, which never leaves it.
    Transit,
}

/// What seals job secrets (ADR 0111, issue #447 item 23).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum SealerKind {
    /// Nothing: job secrets are off, and none is stored in clear.
    None,
    /// A 256-bit key in a file.
    File,
    /// An OpenBao Transit key, which never leaves it.
    Transit,
}

/// How job secrets are sealed at rest (ADR 0111), for the roles that serve the user API or the
/// job API.
#[derive(Args, Debug)]
pub struct SecretsOptions {
    /// What seals job secrets: `none`, which turns them off, `file`, the key of
    /// `CODEHUB_SECRETS_KEY_FILE`, or `transit`, the OpenBao Transit key
    /// `CODEHUB_SECRETS_TRANSIT_KEY`.
    #[arg(long, env = "CODEHUB_SECRETS_SEALER", value_enum, default_value_t = SealerKind::None)]
    pub secrets_sealer: SealerKind,
    /// The file holding the standard base64 form of a 256-bit key; required with
    /// `--secrets-sealer file`.
    #[arg(long, env = "CODEHUB_SECRETS_KEY_FILE")]
    pub secrets_key_file: Option<PathBuf>,
    /// The name of the Transit key that seals job secrets, with the Transit settings every key
    /// shares.
    #[arg(
        long,
        env = "CODEHUB_SECRETS_TRANSIT_KEY",
        default_value = "codehub-secrets"
    )]
    pub secrets_transit_key: String,
}

/// The longest a job identity token may be valid, in seconds: one hour.
const MAX_JOB_TOKEN_LIFETIME: u32 = 3_600;

/// How check jobs' identity tokens are signed and what they say (ADR 0094, ADR 0122), for the
/// roles that serve the user API or the job API. Off unless `CODEHUB_JOB_TOKEN_ISSUER` is given.
#[derive(Args, Debug)]
pub struct JobTokenOptions {
    /// The `iss` of check jobs' identity tokens: the server's URL as an outside party reaches it,
    /// `http` or `https` with a host and nothing after it. Given, the job API issues them and the
    /// user API publishes their keys and discovery document; absent, both answer 404 and no
    /// other `CODEHUB_JOB_TOKEN_*` setting may be given. It may not be the issuer of the tokens
    /// the server accepts.
    #[arg(long, env = "CODEHUB_JOB_TOKEN_ISSUER")]
    pub job_token_issuer: Option<String>,
    /// The `aud` of every identity token; required with `--job-token-issuer`.
    #[arg(long, env = "CODEHUB_JOB_TOKEN_AUDIENCE")]
    pub job_token_audience: Option<String>,
    /// How long an identity token is valid from its issue, in seconds.
    #[arg(
        long,
        env = "CODEHUB_JOB_TOKEN_LIFETIME_SECONDS",
        default_value_t = 300,
        value_parser = clap::value_parser!(u32).range(60..=i64::from(MAX_JOB_TOKEN_LIFETIME))
    )]
    pub job_token_lifetime_seconds: u32,
    /// Where the key that signs identity tokens is held: a file (`file`) or OpenBao Transit
    /// (`transit`). It is a key of its own, not the AuthZEN client's or the registry's.
    #[arg(long, env = "CODEHUB_JOB_TOKEN_SIGNER", value_enum, default_value_t = SignerKind::File)]
    pub job_token_signer: SignerKind,
    /// The path of the PEM PKCS#8 private key, RSA or P-256, that signs identity tokens; required
    /// with `--job-token-signer file`. The key is read from the file, never from a setting's
    /// value.
    #[arg(long, env = "CODEHUB_JOB_TOKEN_KEY_FILE")]
    pub job_token_key_file: Option<PathBuf>,
    /// The name of the Transit key that signs identity tokens, with the Transit settings every
    /// key shares.
    #[arg(
        long,
        env = "CODEHUB_JOB_TOKEN_TRANSIT_KEY",
        default_value = "codehub-job"
    )]
    pub job_token_transit_key: String,
}

/// The ServiceAccount token a pod's Kubernetes mounts by default.
const SERVICE_ACCOUNT_TOKEN: &str = "/var/run/secrets/kubernetes.io/serviceaccount/token";

/// Where OpenBao Transit is and how codehub logs in to it, shared by every key held there
/// (ADR 0068); read only where a key's signer is `transit`.
#[derive(Args, Debug)]
pub struct TransitOptions {
    /// OpenBao's base URL, such as `https://openbao.openbao:8200`.
    #[arg(long, env = "CODEHUB_TRANSIT_ADDR")]
    pub transit_addr: Option<String>,
    /// The path the Transit secrets engine is mounted at.
    #[arg(long, env = "CODEHUB_TRANSIT_MOUNT", default_value = "transit")]
    pub transit_mount: String,
    /// The path OpenBao's Kubernetes auth method is mounted at.
    #[arg(long, env = "CODEHUB_TRANSIT_AUTH_PATH", default_value = "kubernetes")]
    pub transit_auth_path: String,
    /// The Kubernetes auth role codehub logs in as.
    #[arg(long, env = "CODEHUB_TRANSIT_ROLE")]
    pub transit_role: Option<String>,
    /// The pod's ServiceAccount token, which codehub logs in with; read again at each login.
    #[arg(long, env = "CODEHUB_TRANSIT_TOKEN_FILE", default_value = SERVICE_ACCOUNT_TOKEN)]
    pub transit_token_file: PathBuf,
    /// The path of a PEM file of one or several certificates; where given, OpenBao's certificate
    /// must chain to one of them and the system roots are not trusted for it (ADR 0059).
    #[arg(long, env = "CODEHUB_TRANSIT_CA_FILE")]
    pub transit_ca_file: Option<PathBuf>,
}

/// Where repository and organisation changes are delivered (ADR 0044).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum DirectoryChangesMode {
    /// Nowhere: the outbox is still written, and its entries are discarded as they come due.
    None,
    /// garam's `ApplyEntityChanges`, with the organisation's token.
    Garam,
}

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

/// The options of `bucket`.
#[derive(Args, Debug)]
pub struct BucketOptions {
    /// What to do with the bucket.
    #[command(subcommand)]
    pub(crate) command: BucketCommand,
}

/// The operator's commands on the object store's bucket (issue #468).
#[derive(Subcommand, Debug)]
pub enum BucketCommand {
    /// Mark the bucket as this installation's, though it holds objects and no mark: the step
    /// after checking that its objects are this installation's. The purge and the collection
    /// delete nothing from a bucket that holds objects and no mark, nor from one whose mark the
    /// database does not agree with until it is taken over.
    Claim(BucketClaimOptions),
}

/// The options of `bucket claim`.
#[derive(Args, Debug)]
pub struct BucketClaimOptions {
    #[command(flatten)]
    pub(crate) deployment: BundleDeploymentOptions,
    /// Take over a bucket marked as this installation's that the database does not agree with:
    /// the database was restored to an earlier point, or a copy of it used the bucket. The step
    /// after stopping every other installation using the bucket. Numbers the next repositories
    /// past the highest id the mark records, and writes the mark again.
    #[arg(long)]
    pub(crate) take_over: bool,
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

/// Where a serving role listens.
#[derive(Args, Debug)]
pub struct ListenOptions {
    /// The address to listen on; port 0 takes any free port.
    #[arg(long, env = "CODEHUB_LISTEN", default_value = "127.0.0.1:8080")]
    pub listen: SocketAddr,
    /// The address `/metrics` is served on, alone; the listening address then answers it 404.
    /// Where absent, the listening address serves it.
    #[arg(long, env = "CODEHUB_METRICS_LISTEN")]
    pub metrics_listen: Option<SocketAddr>,
}

/// The database every role reaches.
#[derive(Args)]
pub struct DatabaseOptions {
    /// The URL of the PostgreSQL database holding the metadata.
    #[arg(long, env = "CODEHUB_POSTGRES_URL", hide_env_values = true)]
    pub postgres_url: String,
    /// The most connections this server process holds open to PostgreSQL. The sum over all server
    /// processes must stay below PostgreSQL's `max_connections`, less the connections other
    /// clients use (ADR 0037). At least 2: a check of the object store's mark holds one
    /// connection for its lock while it writes on another (issue #468).
    #[arg(
        long,
        env = "CODEHUB_POSTGRES_POOL_SIZE",
        default_value_t = 40,
        value_parser = clap::value_parser!(u32).range(2..)
    )]
    pub postgres_pool_size: u32,
    #[command(flatten)]
    /// How the pool to the primary behaves (ADR 0054).
    pub postgres: PostgresSettings,
}

/// The object store, and what a client may put in it.
#[derive(Args)]
pub struct ObjectOptions {
    /// The URL of the S3-compatible object store.
    #[arg(long, env = "CODEHUB_S3_ENDPOINT")]
    pub s3_endpoint: String,
    /// The object store's region.
    #[arg(long, env = "CODEHUB_S3_REGION")]
    pub s3_region: String,
    /// The bucket that holds the objects.
    #[arg(long, env = "CODEHUB_S3_BUCKET")]
    pub s3_bucket: String,
    /// The access key the object store is reached with.
    #[arg(long, env = "CODEHUB_S3_ACCESS_KEY")]
    pub s3_access_key: String,
    /// The secret key the object store is reached with.
    #[arg(long, env = "CODEHUB_S3_SECRET_KEY", hide_env_values = true)]
    pub s3_secret_key: String,
    /// The largest object a client may upload, in bytes.
    #[arg(long, env = "CODEHUB_MAX_OBJECT_SIZE", default_value_t = 1024 * 1024 * 1024)]
    pub max_object_size: u64,
    /// The largest file taken, chunked or not, in bytes.
    #[arg(long, env = "CODEHUB_MAX_FILE_SIZE", default_value_t = DEFAULT_MAX_FILE_SIZE)]
    pub max_file_size: u64,
    /// How long an upload or download grant lasts, in seconds.
    #[arg(long, env = "CODEHUB_GRANT_EXPIRY_SECONDS", default_value_t = 900)]
    pub grant_expiry_seconds: u64,
}

/// Where the clients of the user API reach the object store (issue #495), and the keys their
/// grants are signed with (issue #606).
#[derive(Args, Default)]
pub struct PublicObjectOptions {
    /// The URL of the object store as clients of the user API reach it, such as `ch` outside the
    /// cluster; `https`, or `http` for a loopback host only. Where given, the upload and download
    /// grants the user API answers are signed for it, and the job API's grants and the server's
    /// own requests stay at `--s3-endpoint`.
    #[arg(long, env = "CODEHUB_S3_PUBLIC_ENDPOINT")]
    pub s3_public_endpoint: Option<String>,
    /// The access key the grants for `--s3-public-endpoint` are signed with instead of
    /// `--s3-access-key`: one that may only get `objects/*` and put `incoming/*`. Given with
    /// `--s3-public-secret-key` and `--s3-public-endpoint`, or not at all.
    #[arg(long, env = "CODEHUB_S3_PUBLIC_ACCESS_KEY")]
    pub s3_public_access_key: Option<String>,
    /// The secret key of `--s3-public-access-key`.
    #[arg(long, env = "CODEHUB_S3_PUBLIC_SECRET_KEY", hide_env_values = true)]
    pub s3_public_secret_key: Option<String>,
}

/// The address clients of the user API reach the object store at, and the keys the grants for it
/// are signed with where they are not the store's own.
#[derive(Clone, Copy)]
pub(crate) struct PublicObjects<'a> {
    pub(crate) endpoint: &'a str,
    pub(crate) keys: Option<PublicKeys<'a>>,
}

/// The access key and secret key of [`PublicObjects`].
#[derive(Clone, Copy)]
pub(crate) struct PublicKeys<'a> {
    pub(crate) access_key: &'a str,
    pub(crate) secret_key: &'a str,
}

impl PublicObjectOptions {
    /// The public endpoint, where one is given: an empty value is none, as where the variable is
    /// set to nothing.
    pub fn endpoint(&self) -> Option<&str> {
        given(self.s3_public_endpoint.as_ref())
    }

    /// The public endpoint and its keys, none where no endpoint is given. An empty value is none.
    ///
    /// # Errors
    ///
    /// [`Error::IncompatibleSettings`] where one of the two keys is given without the other, or
    /// both without the endpoint.
    pub(crate) fn select(&self) -> Result<Option<PublicObjects<'_>>, Error> {
        let keys = match (
            given(self.s3_public_access_key.as_ref()),
            given(self.s3_public_secret_key.as_ref()),
        ) {
            (Some(access_key), Some(secret_key)) => Some(PublicKeys {
                access_key,
                secret_key,
            }),
            (None, None) => None,
            (Some(_), None) | (None, Some(_)) => {
                return Err(Error::IncompatibleSettings(
                    "CODEHUB_S3_PUBLIC_ACCESS_KEY and CODEHUB_S3_PUBLIC_SECRET_KEY are given \
                     together or not at all",
                ));
            }
        };
        match (self.endpoint(), keys) {
            (Some(endpoint), keys) => Ok(Some(PublicObjects { endpoint, keys })),
            (None, None) => Ok(None),
            (None, Some(_)) => Err(Error::IncompatibleSettings(
                "CODEHUB_S3_PUBLIC_ACCESS_KEY and CODEHUB_S3_PUBLIC_SECRET_KEY sign only the \
                 grants for CODEHUB_S3_PUBLIC_ENDPOINT, which is not given",
            )),
        }
    }
}

/// `value`, where it is given and not empty.
fn given(value: Option<&String>) -> Option<&str> {
    value.map(String::as_str).filter(|value| !value.is_empty())
}

/// How callers are verified.
#[derive(Args)]
pub struct IdentityOptions {
    /// How callers are verified: an OIDC JWT offline, or RFC 7662 introspection.
    #[arg(long, env = "CODEHUB_IDENTITY", value_enum, default_value_t = Identity::Oidc)]
    pub identity: Identity,
    /// The issuer of the tokens the server accepts; required with `--identity oidc`.
    #[arg(long, env = "CODEHUB_OIDC_ISSUER")]
    pub oidc_issuer: Option<String>,
    /// The audience the accepted tokens are issued for; required with `--identity oidc`.
    #[arg(long, env = "CODEHUB_OIDC_AUDIENCE")]
    pub oidc_audience: Option<String>,
    /// The shortest time between two fetches of the issuer's key set, in seconds.
    #[arg(long, env = "CODEHUB_JWKS_MIN_REFETCH_SECONDS", default_value_t = 60)]
    pub jwks_min_refetch_seconds: u64,
    /// The introspection endpoint of the issuer; required with `--identity introspection`.
    #[arg(long, env = "CODEHUB_INTROSPECTION_ENDPOINT")]
    pub introspection_endpoint: Option<String>,
    /// The client id the server authenticates to the introspection endpoint with; required with
    /// `--identity introspection`.
    #[arg(long, env = "CODEHUB_INTROSPECTION_CLIENT_ID")]
    pub introspection_client_id: Option<String>,
    /// The client secret the server authenticates to the introspection endpoint with; required
    /// with `--identity introspection`.
    #[arg(
        long,
        env = "CODEHUB_INTROSPECTION_CLIENT_SECRET",
        hide_env_values = true
    )]
    pub introspection_client_secret: Option<String>,
    /// The issuer named where an introspection response has no `iss`; required with
    /// `--identity introspection`.
    #[arg(long, env = "CODEHUB_INTROSPECTION_ISSUER")]
    pub introspection_issuer: Option<String>,
    /// The audience the accepted tokens are issued for; required with
    /// `--identity introspection`.
    #[arg(long, env = "CODEHUB_INTROSPECTION_AUDIENCE")]
    pub introspection_audience: Option<String>,
}

/// Who decides what a caller may do.
#[derive(Args, Debug)]
pub struct AuthorisationOptions {
    /// How callers are authorised: grants in PostgreSQL, or an AuthZEN decision point in the
    /// external administration mode.
    #[arg(long, env = "CODEHUB_AUTHORISATION", value_enum, default_value_t = Authorisation::Postgres)]
    pub authorisation: Authorisation,
    /// The base URL of the AuthZEN decision point; required with `--authorisation authzen`.
    #[arg(long, env = "CODEHUB_AUTHZEN_URL")]
    pub authzen_url: Option<String>,
    /// Sends one AuthZEN Access Evaluations request for many resources where the decision point
    /// advertises it, instead of one evaluation per resource. Turn it on only where the decision
    /// point decides each evaluation by its own resource properties (ADR 0041).
    #[arg(long, env = "CODEHUB_AUTHZEN_EVALUATIONS")]
    pub authzen_evaluations: bool,
    /// How long, in seconds, the decision point's answer is used for a landing, from when it was
    /// asked; 1 to 300 (ADR 0117). A permission taken away there works that much longer. A landing
    /// whose paths are not all answered within it is answered `busy`.
    #[arg(
        long,
        env = "CODEHUB_AUTHZEN_ANSWER_LIMIT_SECONDS",
        default_value_t = OUTSIDE_LIMIT.as_secs(),
        value_parser = clap::value_parser!(u64).range(1..=MAX_OUTSIDE_LIMIT.as_secs())
    )]
    pub authzen_answer_limit_seconds: u64,
}

impl AuthorisationOptions {
    /// How long an answer of the decision point is used for a landing.
    pub(crate) const fn answer_limit(&self) -> Duration {
        Duration::from_secs(self.authzen_answer_limit_seconds)
    }
}

/// The client that gets the AuthZEN decision point's token, which delivering changes to garam
/// shares (ADR 0043).
#[derive(Args)]
pub struct AuthzenClientOptions {
    /// The token endpoint the decision point's bearer token is obtained from by a signed
    /// assertion; required with `--authorisation authzen`.
    #[arg(long, env = "CODEHUB_AUTHZEN_TOKEN_ENDPOINT")]
    pub authzen_token_endpoint: Option<String>,
    /// The client id used at that token endpoint; required with `--authorisation authzen`, except
    /// under `--authzen-profile grn`, where it defaults to
    /// `grn:{organisation}/iam/installation/codehub`. It is a template holding `{organisation}`,
    /// one client per organisation.
    #[arg(long, env = "CODEHUB_AUTHZEN_CLIENT_ID")]
    pub authzen_client_id: Option<String>,
    /// The names the AuthZEN adapter sends: codehub's own (`plain`) or garam's (`grn`, which needs
    /// `--authorisation authzen`).
    #[arg(long, env = "CODEHUB_AUTHZEN_PROFILE", value_enum, default_value_t = AuthzenProfile::Plain)]
    pub authzen_profile: AuthzenProfile,
    /// How the adapter authenticates to the token endpoint: by a signed assertion of one client
    /// per organisation (`private-key-jwt`), the only way it has.
    #[arg(long, env = "CODEHUB_AUTHZEN_CLIENT_AUTHENTICATION", value_enum, default_value_t = AuthzenClientAuthentication::PrivateKeyJwt)]
    pub authzen_client_authentication: AuthzenClientAuthentication,
    /// Where the key that signs the assertions is held: a file (`file`) or OpenBao Transit
    /// (`transit`).
    #[arg(long, env = "CODEHUB_AUTHZEN_SIGNER", value_enum, default_value_t = SignerKind::File)]
    pub authzen_signer: SignerKind,
    /// The path of the PEM PKCS#8 private key that signs the assertions; required with
    /// `--authzen-signer file`. The key is
    /// read from the file, never from a setting's value.
    #[arg(long, env = "CODEHUB_AUTHZEN_KEY_FILE")]
    pub authzen_key_file: Option<PathBuf>,
    /// The name of the Transit key that signs the assertions; required with
    /// `--authzen-signer transit`.
    #[arg(long, env = "CODEHUB_AUTHZEN_TRANSIT_KEY")]
    pub authzen_transit_key: Option<String>,
    /// The path of a PEM file of one or several certificates; where given, the token endpoint's
    /// certificate must chain to one of them and the system roots are not trusted for it (ADR
    /// 0059). Read at start; a rotated file needs a restart.
    #[arg(long, env = "CODEHUB_AUTHZEN_TOKEN_CA_FILE")]
    pub authzen_token_ca_file: Option<PathBuf>,
    /// The path of a PEM file of one or several certificates; where given, the decision point's
    /// and garam's policy service's certificate must chain to one of them and the system roots
    /// are not trusted for them (ADR 0059). Read at start; a rotated file needs a restart.
    #[arg(long, env = "CODEHUB_AUTHZEN_CA_FILE")]
    pub authzen_ca_file: Option<PathBuf>,
    /// The `kid` of the key file, where a name other than its RFC 7638 thumbprint is already
    /// registered; optional, and refused with `--authzen-signer transit`.
    #[arg(long, env = "CODEHUB_AUTHZEN_KEY_ID")]
    pub authzen_key_id: Option<String>,
    /// The issuer identifier of the token endpoint's authorization server, the assertions'
    /// audience; required with `--authorisation authzen`.
    #[arg(long, env = "CODEHUB_AUTHZEN_ISSUER")]
    pub authzen_issuer: Option<String>,
    /// Sent as the token request's `audience` parameter where given.
    #[arg(long, env = "CODEHUB_AUTHZEN_AUDIENCE")]
    pub authzen_audience: Option<String>,
    /// OpenBao Transit, where `--authzen-signer transit`.
    #[command(flatten)]
    pub transit: TransitOptions,
}

/// When an idle workspace expires (ADR 0075).
#[derive(Args, Debug)]
pub struct ExpiryOptions {
    /// The days a workspace may go with nothing recorded into it before it is closed without
    /// landing; 0 never closes one. A workspace with a run that has not ended stays.
    #[arg(
        long,
        env = "CODEHUB_WORKSPACE_IDLE_DAYS",
        default_value_t = DEFAULT_WORKSPACE_IDLE_DAYS,
        value_parser = clap::value_parser!(u32).range(0..=MAX_WORKSPACE_IDLE_DAYS)
    )]
    pub workspace_idle_days: u32,
}

impl ExpiryOptions {
    /// The idle time after which a workspace expires; `None` where none does.
    pub(crate) fn idle(&self) -> Option<Duration> {
        (self.workspace_idle_days > 0)
            .then(|| Duration::from_secs(u64::from(self.workspace_idle_days) * SECONDS_PER_DAY))
    }
}

/// How a landing is retried.
#[derive(Args, Debug)]
pub struct LandingOptions {
    /// The most times a landing is tried where `main` keeps moving under it, at least one; when
    /// they are spent the landing is answered as moved (ADR 0036).
    #[arg(long, env = "CODEHUB_LANDING_ATTEMPTS", default_value_t = LandingAttempts::DEFAULT)]
    pub landing_attempts: NonZeroU32,
}

/// When the background work queues the checks a landing still owes.
#[derive(Args, Debug)]
pub struct OwedChecksOptions {
    /// How old an owed-checks entry is, in seconds, before its checks are queued in the
    /// background: the time a landing has to queue them itself (ADR 0076).
    #[arg(long, env = "CODEHUB_OWED_CHECKS_GRACE_SECONDS", default_value_t = 60, value_parser = clap::value_parser!(u64).range(0..=3600))]
    pub owed_checks_grace_seconds: u64,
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

/// The collection of the objects nothing references (ADR 0083), which every repository has.
#[derive(Args, Debug)]
pub struct CollectionOptions {
    /// Sweeps the repositories' objects and deletes those nothing references; on unless given
    /// `false`. A sweep deletes nothing from an object store not marked as this installation's.
    #[arg(
        long,
        env = "CODEHUB_COLLECTION_ENABLED",
        default_value_t = true,
        action = clap::ArgAction::Set,
        value_parser = clap::builder::BoolishValueParser::new()
    )]
    pub collection_enabled: bool,
    /// The hours from one sweep of a repository's objects to its next.
    #[arg(
        long,
        env = "CODEHUB_COLLECTION_INTERVAL_HOURS",
        default_value_t = 24,
        value_parser = clap::value_parser!(u32).range(1..=8760)
    )]
    pub collection_interval_hours: u32,
    /// The days an object nothing references is kept before a sweep marks it, and a mark before
    /// the object is deleted; at least 2, so that an upload in flight is never taken.
    #[arg(
        long,
        env = "CODEHUB_COLLECTION_GRACE_DAYS",
        default_value_t = 7,
        value_parser = clap::value_parser!(u32).range(2..=36500)
    )]
    pub collection_grace_days: u32,
}

impl CollectionOptions {
    /// What the sweeps keep to.
    pub(crate) fn settings(&self) -> CollectionSettings {
        CollectionSettings {
            interval: Duration::from_secs(u64::from(self.collection_interval_hours) * 60 * 60),
            grace: Duration::from_secs(u64::from(self.collection_grace_days) * SECONDS_PER_DAY),
        }
    }
}

/// How runners claim jobs.
#[derive(Args, Debug)]
pub struct RunnerOptions {
    /// How long a runner's claim is held waiting for a job before it is answered with none, in
    /// seconds.
    #[arg(long, env = "CODEHUB_RUNNER_CLAIM_HOLD", default_value_t = DEFAULT_CLAIM_HOLD)]
    pub runner_claim_hold: u64,
    /// How often a runner is told to heartbeat, in seconds, at least one.
    #[arg(long, env = "CODEHUB_RUNNER_HEARTBEAT_INTERVAL", default_value_t = DEFAULT_HEARTBEAT_INTERVAL)]
    pub runner_heartbeat_interval: NonZeroU32,
    /// How long a claim or a heartbeat holds a job for its runner, in seconds; it must exceed the
    /// heartbeat interval, or a runner loses its job between two heartbeats.
    #[arg(long, env = "CODEHUB_RUNNER_LEASE", default_value_t = DEFAULT_LEASE)]
    pub runner_lease: NonZeroU32,
}

/// The runner API over SPIFFE mTLS (ADR 0093, issue #436): a listener of its own that answers only
/// `/v1/runner/`, to runners presenting an X.509-SVID of one trust domain, and the files the
/// deployment writes this process's own SVID to. Off unless its listener is given.
#[derive(Args, Debug, Default)]
pub struct RunnerMtlsOptions {
    /// The address of the runner API's mTLS listener, which answers only `/v1/runner/`, to a
    /// runner presenting an X.509-SVID of `--spiffe-trust-domain`; none where absent.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_MTLS_LISTEN",
        requires_all = ["spiffe_trust_domain", "spiffe_certificate", "spiffe_key", "spiffe_bundle"]
    )]
    pub runner_mtls_listen: Option<SocketAddr>,
    /// Refuses a runner's bearer token on the HTTP listener, so that a runner calls over the mTLS
    /// listener alone. The job API's routes still take a job token there.
    #[arg(
        long,
        env = "CODEHUB_RUNNER_MTLS_ONLY",
        requires = "runner_mtls_listen"
    )]
    pub runner_mtls_only: bool,
    /// The SPIFFE trust domain whose runners the mTLS listener takes, as `example.org`.
    #[arg(long, env = "CODEHUB_SPIFFE_TRUST_DOMAIN", value_parser = trust_domain)]
    pub spiffe_trust_domain: Option<String>,
    #[command(flatten)]
    /// The SVID the listener presents.
    pub spiffe: SpiffeOptions,
}

/// This process's X.509-SVID (ADR 0093), which it presents to the peers it calls or serves over
/// SPIFFE mTLS: the runner API's mTLS listener, and the purge's calls to zot.
#[derive(Args, Clone, Debug, Default)]
pub struct SpiffeOptions {
    /// The file holding this process's X.509-SVID and any intermediates, PEM, leaf first; read
    /// again when it changes.
    #[arg(long, env = "CODEHUB_SPIFFE_CERTIFICATE")]
    pub spiffe_certificate: Option<PathBuf>,
    /// The file holding the X.509-SVID's private key, PEM; read again when it changes.
    #[arg(long, env = "CODEHUB_SPIFFE_KEY")]
    pub spiffe_key: Option<PathBuf>,
    /// The file holding the trust domain's bundle, its CA certificates, PEM, which the SVIDs of
    /// the peers chain to; read again when it changes.
    #[arg(long, env = "CODEHUB_SPIFFE_BUNDLE")]
    pub spiffe_bundle: Option<PathBuf>,
}

/// Which SPIFFE IDs each organisation may register a runner by (issue #537), for a role that
/// serves the user API.
#[derive(Args, Debug, Default)]
pub struct RunnerRegistrationOptions {
    /// The SPIFFE IDs each organisation may register a runner by, as
    /// `<SPIFFE ID or prefix ending in '/'>=<organisation>` entries separated by commas; empty
    /// refuses every registration by a SPIFFE ID.
    #[arg(long, env = "CODEHUB_RUNNER_SPIFFE_ORGS", default_value = "")]
    pub runner_spiffe_orgs: SpiffeGrants,
}

/// Parses a SPIFFE trust domain: lowercase letters, digits, `.`, `-` and `_` (SPIFFE-ID §2.1).
fn trust_domain(text: &str) -> Result<String, String> {
    if spiffe_tls::trust_domain(&format!("spiffe://{text}")) == Some(text) {
        Ok(text.to_owned())
    } else {
        Err("a trust domain holds only lowercase letters, digits, '.', '-' and '_'".to_owned())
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

/// Each impl below destructures its struct without `..`, so a field added later does not compile
/// until it is listed, and listing it is the moment to decide whether it is a secret. Secrets
/// print as `<redacted>`.
impl fmt::Debug for DatabaseOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            postgres_url,
            postgres_pool_size,
            postgres,
        } = self;
        f.debug_struct("DatabaseOptions")
            .field("postgres_url", &redact_url(postgres_url))
            .field("postgres_pool_size", postgres_pool_size)
            .field("postgres", postgres)
            .finish()
    }
}

impl fmt::Debug for ObjectOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            s3_endpoint,
            s3_region,
            s3_bucket,
            s3_access_key,
            s3_secret_key: _,
            max_object_size,
            max_file_size,
            grant_expiry_seconds,
        } = self;
        f.debug_struct("ObjectOptions")
            .field("s3_endpoint", s3_endpoint)
            .field("s3_region", s3_region)
            .field("s3_bucket", s3_bucket)
            .field("s3_access_key", s3_access_key)
            .field("s3_secret_key", &REDACTED)
            .field("max_object_size", max_object_size)
            .field("max_file_size", max_file_size)
            .field("grant_expiry_seconds", grant_expiry_seconds)
            .finish()
    }
}

impl fmt::Debug for PublicObjectOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            s3_public_endpoint,
            s3_public_access_key,
            s3_public_secret_key,
        } = self;
        f.debug_struct("PublicObjectOptions")
            .field("s3_public_endpoint", s3_public_endpoint)
            .field("s3_public_access_key", s3_public_access_key)
            .field(
                "s3_public_secret_key",
                &s3_public_secret_key.as_ref().map(|_| REDACTED),
            )
            .finish()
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

impl fmt::Debug for IdentityOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            identity,
            oidc_issuer,
            oidc_audience,
            jwks_min_refetch_seconds,
            introspection_endpoint,
            introspection_client_id,
            introspection_client_secret,
            introspection_issuer,
            introspection_audience,
        } = self;
        f.debug_struct("IdentityOptions")
            .field("identity", identity)
            .field("oidc_issuer", oidc_issuer)
            .field("oidc_audience", oidc_audience)
            .field("jwks_min_refetch_seconds", jwks_min_refetch_seconds)
            .field("introspection_endpoint", introspection_endpoint)
            .field("introspection_client_id", introspection_client_id)
            .field(
                "introspection_client_secret",
                &introspection_client_secret.as_ref().map(|_| REDACTED),
            )
            .field("introspection_issuer", introspection_issuer)
            .field("introspection_audience", introspection_audience)
            .finish()
    }
}

impl fmt::Debug for AuthzenClientOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            authzen_token_endpoint,
            authzen_client_id,
            authzen_profile,
            authzen_client_authentication,
            authzen_signer,
            authzen_key_file,
            authzen_transit_key,
            authzen_token_ca_file,
            authzen_ca_file,
            authzen_key_id,
            authzen_issuer,
            authzen_audience,
            transit,
        } = self;
        f.debug_struct("AuthzenClientOptions")
            .field("authzen_token_endpoint", authzen_token_endpoint)
            .field("authzen_client_id", authzen_client_id)
            .field("authzen_profile", authzen_profile)
            .field(
                "authzen_client_authentication",
                authzen_client_authentication,
            )
            .field("authzen_signer", authzen_signer)
            .field("authzen_key_file", authzen_key_file)
            .field("authzen_transit_key", authzen_transit_key)
            .field("authzen_token_ca_file", authzen_token_ca_file)
            .field("authzen_ca_file", authzen_ca_file)
            .field("authzen_key_id", authzen_key_id)
            .field("authzen_issuer", authzen_issuer)
            .field("authzen_audience", authzen_audience)
            .field("transit", transit)
            .finish()
    }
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

/// How check jobs' identity tokens are issued, with the key that signs them (ADR 0122).
pub(crate) struct JobTokenMode {
    /// Their `iss`, the server's URL.
    pub(crate) issuer: String,
    /// Their `aud`.
    pub(crate) audience: String,
    /// How long each is valid, in seconds.
    pub(crate) lifetime: u32,
    /// The key that signs them, already read where it is a file.
    pub(crate) signer: SignerMode,
}

/// What seals job secrets, with the settings it needs (ADR 0111).
pub(crate) enum SealerMode {
    /// Nothing: job secrets are off.
    None,
    /// The key in the file at this path.
    File(PathBuf),
    /// A key in OpenBao Transit.
    Transit {
        settings: TransitSettings,
        /// The only authorities OpenBao is trusted through, none for the system roots.
        ca: Option<PinnedCa>,
        key: String,
    },
}

/// The identity verification selected, with the settings it needs.
pub(crate) enum IdentityMode<'a> {
    /// An OpenID Connect JWT, verified offline.
    Oidc { issuer: &'a str, audience: &'a str },
    /// RFC 7662 introspection.
    Introspection {
        endpoint: &'a str,
        client_id: &'a str,
        client_secret: &'a str,
        issuer: &'a str,
        audience: &'a str,
    },
}

/// The authorisation decision selected, with the settings it needs.
pub(crate) enum AuthorisationMode<'a> {
    /// Grants kept in PostgreSQL; repository changes go nowhere.
    Postgres,
    /// An AuthZEN decision point.
    Authzen(Box<AuthzenMode<'a>>),
}

/// The AuthZEN decision point and the changes that share its token client.
pub(crate) struct AuthzenMode<'a> {
    pub(crate) url: &'a str,
    pub(crate) token_endpoint: &'a str,
    /// How the token client authenticates, the key file already read.
    pub(crate) authentication: ClientAuthentication,
    /// The only authorities the token endpoint is trusted through, none for the system roots.
    pub(crate) token_ca: Option<PinnedCa>,
    /// The only authorities the decision point and garam's policy service are trusted through,
    /// none for the system roots.
    pub(crate) policy_ca: Option<PinnedCa>,
    pub(crate) profile: AuthzenProfile,
    /// The base URL of garam's policy service where changes are delivered to garam, none where
    /// they go nowhere.
    pub(crate) garam_url: Option<&'a str>,
}

/// How the token client authenticates, as selected: a signed assertion, one client per
/// organisation (`private_key_jwt`); the composition site builds the signer.
pub(crate) struct ClientAuthentication {
    pub(crate) client_id_template: String,
    pub(crate) issuer: String,
    pub(crate) signer: SignerMode,
}

/// The signer selected for a key, with what it needs.
pub(crate) enum SignerMode {
    /// A PEM key, read from its file, named by `kid` where given and else by its thumbprint.
    File { pem: Vec<u8>, kid: Option<String> },
    /// A key in OpenBao Transit.
    Transit {
        settings: TransitSettings,
        /// The only authorities OpenBao is trusted through, none for the system roots.
        ca: Option<PinnedCa>,
        key: String,
    },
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

    /// How check jobs' identity tokens are issued, none where no issuer is given. The issuer
    /// may not be one whose tokens the server accepts: its discovery document would be the
    /// server's own, and the server would accept the jobs' tokens as callers (ADR 0122).
    fn select_job_tokens(&self) -> Result<Option<JobTokenMode>, Error> {
        let tokens = self.job_tokens;
        let Some(issuer) = tokens.job_token_issuer.as_deref() else {
            if tokens.job_token_audience.is_some() || tokens.job_token_key_file.is_some() {
                return Err(Error::IncompatibleSettings(
                    "CODEHUB_JOB_TOKEN_AUDIENCE and CODEHUB_JOB_TOKEN_KEY_FILE go with \
                     CODEHUB_JOB_TOKEN_ISSUER",
                ));
            }
            return Ok(None);
        };
        if !is_bare_origin(issuer) {
            return Err(Error::IncompatibleSettings(
                "CODEHUB_JOB_TOKEN_ISSUER is an http or https URL with a host and nothing after \
                 it, not even a slash",
            ));
        }
        let accepted = match self.identity.identity {
            Identity::Oidc => self.identity.oidc_issuer.as_deref(),
            Identity::Introspection => self.identity.introspection_issuer.as_deref(),
        };
        if accepted.is_some_and(|accepted| accepted.trim_end_matches('/') == issuer) {
            return Err(Error::IncompatibleSettings(
                "CODEHUB_JOB_TOKEN_ISSUER may not be the issuer of the tokens the server \
                 accepts (CODEHUB_OIDC_ISSUER or CODEHUB_INTROSPECTION_ISSUER), such as the \
                 login module's",
            ));
        }
        self.refuse_the_login_issuer(issuer)?;
        let audience = require(
            &tokens.job_token_audience,
            "--job-token-audience (CODEHUB_JOB_TOKEN_AUDIENCE)",
        )?;
        let signer = match tokens.job_token_signer {
            SignerKind::File => {
                let key_file = tokens
                    .job_token_key_file
                    .as_ref()
                    .ok_or(Error::MissingSetting(
                        "--job-token-key-file (CODEHUB_JOB_TOKEN_KEY_FILE)",
                    ))?;
                let pem = std::fs::read(key_file).map_err(|error| {
                    Error::JobTokens(format!("reading {}: {error}", key_file.display()))
                })?;
                SignerMode::File { pem, kid: None }
            }
            SignerKind::Transit => {
                if tokens.job_token_key_file.is_some() {
                    return Err(Error::IncompatibleSettings(
                        "CODEHUB_JOB_TOKEN_KEY_FILE goes with CODEHUB_JOB_TOKEN_SIGNER=file, \
                         not transit",
                    ));
                }
                select_transit(&self.client.transit, &tokens.job_token_transit_key)?
            }
        };
        self.refuse_a_shared_job_key(&signer)?;
        Ok(Some(JobTokenMode {
            issuer: issuer.to_owned(),
            audience: audience.to_owned(),
            lifetime: tokens.job_token_lifetime_seconds,
            signer,
        }))
    }

    /// Refuses a job token issuer that is the login module's issuer, where this role runs the
    /// module: the two would publish their discovery documents at one URL (ADR 0122). The login
    /// issuer is compared without a trailing slash, as the job token issuer has none.
    fn refuse_the_login_issuer(&self, issuer: &str) -> Result<(), Error> {
        let login = self.login.and_then(|login| login.login_issuer.as_deref());
        if login.is_some_and(|login| login.trim_end_matches('/') == issuer) {
            return Err(Error::IncompatibleSettings(
                "CODEHUB_JOB_TOKEN_ISSUER may not be CODEHUB_LOGIN_ISSUER: each issuer publishes \
                 a discovery document of its own",
            ));
        }
        Ok(())
    }

    /// Refuses a job token key file that holds the AuthZEN client's or the registry's key: a leak
    /// of one key would then mint both (ADR 0122). A Transit key is refused in
    /// [`Self::refuse_a_shared_transit_key`].
    fn refuse_a_shared_job_key(&self, signer: &SignerMode) -> Result<(), Error> {
        let SignerMode::File { pem, .. } = signer else {
            return Ok(());
        };
        let shared = [
            self.client.authzen_key_file.as_ref(),
            self.registry
                .and_then(|registry| registry.registry_key_file.as_ref()),
        ]
        .into_iter()
        .flatten()
        // A file that cannot be read signs nothing; its own setting says so.
        .any(|other| std::fs::read(other).is_ok_and(|other| other == *pem));
        if shared {
            return Err(Error::IncompatibleSettings(
                "the job token key is a key of its own: CODEHUB_JOB_TOKEN_KEY_FILE may not hold \
                 the key of CODEHUB_AUTHZEN_KEY_FILE or CODEHUB_REGISTRY_KEY_FILE",
            ));
        }
        Ok(())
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

    /// What seals job secrets: a key file or a Transit key with the Transit settings every key
    /// shares, or nothing.
    fn select_sealer(&self) -> Result<SealerMode, Error> {
        let secrets = self.secrets;
        match secrets.secrets_sealer {
            SealerKind::None => match secrets.secrets_key_file {
                Some(_) => Err(Error::IncompatibleSettings(
                    "CODEHUB_SECRETS_KEY_FILE goes with CODEHUB_SECRETS_SEALER=file",
                )),
                None => Ok(SealerMode::None),
            },
            SealerKind::File => secrets
                .secrets_key_file
                .clone()
                .map(SealerMode::File)
                .ok_or(Error::MissingSetting(
                    "--secrets-key-file (CODEHUB_SECRETS_KEY_FILE)",
                )),
            SealerKind::Transit => {
                if secrets.secrets_key_file.is_some() {
                    return Err(Error::IncompatibleSettings(
                        "CODEHUB_SECRETS_KEY_FILE goes with CODEHUB_SECRETS_SEALER=file, not transit",
                    ));
                }
                let (settings, ca) = transit_session(&self.client.transit)?;
                Ok(SealerMode::Transit {
                    settings,
                    ca,
                    key: secrets.secrets_transit_key.clone(),
                })
            }
        }
    }

    fn select_authzen(&self) -> Result<AuthzenMode<'a>, Error> {
        let url = require(
            &self.authorisation.authzen_url,
            "--authzen-url (CODEHUB_AUTHZEN_URL)",
        )?;
        let (token_endpoint, authentication) = select_client(self.client)?;
        let token_ca = read_ca(
            self.client.authzen_token_ca_file.as_ref(),
            "CODEHUB_AUTHZEN_TOKEN_CA_FILE",
        )?;
        let policy_ca = read_ca(
            self.client.authzen_ca_file.as_ref(),
            "CODEHUB_AUTHZEN_CA_FILE",
        )?;
        let garam_url = match self.directory {
            Some(directory) if directory.directory_changes == DirectoryChangesMode::Garam => {
                Some(select_garam_url(self.client, directory)?)
            }
            _ => None,
        };
        Ok(AuthzenMode {
            url,
            token_endpoint,
            authentication,
            token_ca,
            policy_ca,
            profile: self.client.authzen_profile,
            garam_url,
        })
    }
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

/// Checks that the lease outlasts the heartbeat interval.
fn check_runner_lease(runner: &RunnerOptions) -> Result<(), Error> {
    if runner.runner_lease > runner.runner_heartbeat_interval {
        Ok(())
    } else {
        Err(Error::RunnerLease {
            lease: runner.runner_lease,
            heartbeat: runner.runner_heartbeat_interval,
        })
    }
}

fn select_identity(options: &IdentityOptions) -> Result<IdentityMode<'_>, Error> {
    Ok(match options.identity {
        Identity::Oidc => IdentityMode::Oidc {
            issuer: require(&options.oidc_issuer, "--oidc-issuer (CODEHUB_OIDC_ISSUER)")?,
            audience: require(
                &options.oidc_audience,
                "--oidc-audience (CODEHUB_OIDC_AUDIENCE)",
            )?,
        },
        Identity::Introspection => IdentityMode::Introspection {
            endpoint: require(
                &options.introspection_endpoint,
                "--introspection-endpoint (CODEHUB_INTROSPECTION_ENDPOINT)",
            )?,
            client_id: require(
                &options.introspection_client_id,
                "--introspection-client-id (CODEHUB_INTROSPECTION_CLIENT_ID)",
            )?,
            client_secret: require(
                &options.introspection_client_secret,
                "--introspection-client-secret (CODEHUB_INTROSPECTION_CLIENT_SECRET)",
            )?,
            issuer: require(
                &options.introspection_issuer,
                "--introspection-issuer (CODEHUB_INTROSPECTION_ISSUER)",
            )?,
            audience: require(
                &options.introspection_audience,
                "--introspection-audience (CODEHUB_INTROSPECTION_AUDIENCE)",
            )?,
        },
    })
}

const CLIENT_ID_SETTING: &str = "--authzen-client-id (CODEHUB_AUTHZEN_CLIENT_ID)";

/// The token endpoint and how the token client authenticates to it, the key file read.
fn select_client(client: &AuthzenClientOptions) -> Result<(&str, ClientAuthentication), Error> {
    let token_endpoint = require(
        &client.authzen_token_endpoint,
        "--authzen-token-endpoint (CODEHUB_AUTHZEN_TOKEN_ENDPOINT)",
    )?;
    let authentication = match client.authzen_client_authentication {
        AuthzenClientAuthentication::PrivateKeyJwt => {
            let issuer = require(
                &client.authzen_issuer,
                "--authzen-issuer (CODEHUB_AUTHZEN_ISSUER)",
            )?;
            let client_id_template = match client.authzen_profile {
                AuthzenProfile::Grn => client
                    .authzen_client_id
                    .as_deref()
                    .unwrap_or(GARAM_CLIENT_ID_TEMPLATE),
                AuthzenProfile::Plain => require(&client.authzen_client_id, CLIENT_ID_SETTING)?,
            };
            ClientAuthentication {
                client_id_template: client_id_template.to_owned(),
                issuer: issuer.to_owned(),
                signer: select_authzen_signer(client)?,
            }
        }
    };
    Ok((token_endpoint, authentication))
}

/// The signer of the AuthZEN client's assertions: its key file read, or its Transit key named.
fn select_authzen_signer(client: &AuthzenClientOptions) -> Result<SignerMode, Error> {
    match client.authzen_signer {
        SignerKind::File => {
            let key_file = client
                .authzen_key_file
                .as_ref()
                .ok_or(Error::MissingSetting(
                    "--authzen-key-file (CODEHUB_AUTHZEN_KEY_FILE)",
                ))?;
            let pem =
                std::fs::read(key_file).map_err(|error| Error::KeyFile(key_file.clone(), error))?;
            Ok(SignerMode::File {
                pem,
                kid: client.authzen_key_id.clone(),
            })
        }
        SignerKind::Transit => {
            // A Transit key is named by its thumbprint alone, and no file holds it (ADR 0068).
            if client.authzen_key_id.is_some() {
                return Err(Error::IncompatibleSettings(
                    "CODEHUB_AUTHZEN_KEY_ID names a key file; \
                     CODEHUB_AUTHZEN_SIGNER=transit names its keys by thumbprint",
                ));
            }
            if client.authzen_key_file.is_some() {
                return Err(Error::IncompatibleSettings(
                    "CODEHUB_AUTHZEN_KEY_FILE goes with CODEHUB_AUTHZEN_SIGNER=file, \
                     not transit",
                ));
            }
            let key = require(
                &client.authzen_transit_key,
                "--authzen-transit-key (CODEHUB_AUTHZEN_TRANSIT_KEY)",
            )?;
            select_transit(&client.transit, key)
        }
    }
}

/// The Transit signer of `key`, with the settings every Transit key shares.
pub(crate) fn select_transit(transit: &TransitOptions, key: &str) -> Result<SignerMode, Error> {
    let (settings, ca) = transit_session(transit)?;
    Ok(SignerMode::Transit {
        settings,
        ca,
        key: key.to_owned(),
    })
}

/// The settings every Transit key shares, and the authorities OpenBao is trusted through.
pub(crate) fn transit_session(
    transit: &TransitOptions,
) -> Result<(TransitSettings, Option<PinnedCa>), Error> {
    let settings = TransitSettings {
        address: require(
            &transit.transit_addr,
            "--transit-addr (CODEHUB_TRANSIT_ADDR)",
        )?
        .to_owned(),
        mount: transit.transit_mount.clone(),
        auth_path: transit.transit_auth_path.clone(),
        role: require(
            &transit.transit_role,
            "--transit-role (CODEHUB_TRANSIT_ROLE)",
        )?
        .to_owned(),
        token_file: transit.transit_token_file.clone(),
    };
    let ca = read_ca(transit.transit_ca_file.as_ref(), "CODEHUB_TRANSIT_CA_FILE")?;
    Ok((settings, ca))
}

/// The authorities in the PEM file a CA setting names, none where it is unset.
fn read_ca(path: Option<&PathBuf>, setting: &'static str) -> Result<Option<PinnedCa>, Error> {
    let Some(path) = path else {
        return Ok(None);
    };
    let refused = |reason: String| Error::CaFile {
        setting,
        path: path.clone(),
        reason,
    };
    let pem = std::fs::read(path).map_err(|error| refused(error.to_string()))?;
    PinnedCa::from_pem(&pem)
        .map(Some)
        .map_err(|error| refused(error.to_string()))
}

/// The URL changes are delivered to garam at, refused under any profile but `grn`.
fn select_garam_url<'a>(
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

/// Delivering changes to garam is refused under any profile but `grn`.
fn garam_needs_grn() -> Error {
    Error::IncompatibleSettings("CODEHUB_DIRECTORY_CHANGES=garam needs CODEHUB_AUTHZEN_PROFILE=grn")
}

/// What stands where a secret would print.
pub(crate) const REDACTED: &str = "<redacted>";

/// The URL with the password of its userinfo, and any `password` query parameter, replaced by
/// `<redacted>`. A string that is not `scheme://authority...` is returned as `<redacted>` whole,
/// since it cannot be told where a secret sits in it.
pub(crate) fn redact_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return REDACTED.to_owned();
    };
    // The userinfo is everything up to the last `@`, so a password holding an unencoded `#`, `?`
    // or `/` is still inside it; the query and fragment are looked for only after the host.
    let (userinfo, rest) = match rest.rsplit_once('@') {
        Some((userinfo, rest)) => (format!("{}@", redact_userinfo(userinfo)), rest),
        None => (String::new(), rest),
    };
    let (location, fragment) = match rest.split_once('#') {
        Some((location, fragment)) => (location, Some(fragment)),
        None => (rest, None),
    };
    let (location, query) = match location.split_once('?') {
        Some((location, query)) => (location, Some(query)),
        None => (location, None),
    };
    let mut redacted = format!("{scheme}://{userinfo}{location}");
    if let Some(query) = query {
        let parameters: Vec<String> = query
            .split('&')
            .map(|parameter| match parameter.split_once('=') {
                Some((name, _)) if name.eq_ignore_ascii_case("password") => {
                    format!("{name}={REDACTED}")
                }
                _ => parameter.to_owned(),
            })
            .collect();
        redacted.push('?');
        redacted.push_str(&parameters.join("&"));
    }
    if let Some(fragment) = fragment {
        redacted.push('#');
        redacted.push_str(fragment);
    }
    redacted
}

/// The userinfo with everything after its first `:` replaced by `<redacted>`.
fn redact_userinfo(userinfo: &str) -> String {
    match userinfo.split_once(':') {
        Some((user, _)) => format!("{user}:{REDACTED}"),
        None => userinfo.to_owned(),
    }
}

/// Whether `url` is `http://` or `https://` followed by a host, and a port where given, alone.
fn is_bare_origin(url: &str) -> bool {
    let authority = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"));
    authority.is_some_and(|authority| {
        !authority.is_empty()
            && !authority.contains(['/', '?', '#', '@'])
            && !authority
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
    })
}

/// The value of an optional setting a mode needs, or [`Error::MissingSetting`] naming `setting`.
fn require<'a>(value: &'a Option<String>, setting: &'static str) -> Result<&'a str, Error> {
    value.as_deref().ok_or(Error::MissingSetting(setting))
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::sync::OnceLock;

    use clap::CommandFactory;

    use crate::overload::RateScope;

    use super::*;

    fn config(postgres_url: &str) -> AllOptions {
        AllOptions {
            telemetry: TelemetryOptions {
                log_format: crate::telemetry::LogFormat::Json,
                log_filter: "info".to_owned(),
            },
            backlog: BacklogOptions {
                backlog_interval: NonZeroU32::MIN,
            },
            listen: ListenOptions {
                listen: SocketAddr::from(([127, 0, 0, 1], 8080)),
                metrics_listen: None,
            },
            database: DatabaseOptions {
                postgres_url: postgres_url.to_owned(),
                postgres_pool_size: 10,
                postgres: PostgresSettings {
                    postgres_acquire_timeout: 5,
                    postgres_statement_timeout: 30,
                    postgres_statement_cache: 100,
                },
            },
            public_objects: PublicObjectOptions {
                s3_public_endpoint: Some("https://objects.example".to_owned()),
                s3_public_access_key: Some("public-access-visible".to_owned()),
                s3_public_secret_key: Some("public-secret-value".to_owned()),
            },
            replica: ReplicaOptions {
                postgres_read_url: Some(
                    "postgres://reader:replica-secret-value@replica.example/db".to_owned(),
                ),
            },
            migration: MigrationOptions {
                postgres_migrate_url: Some(
                    "postgres://migrator:migrate-secret-value@direct.example/db".to_owned(),
                ),
            },
            login: Box::new(LoginOptions {
                login_listen: "127.0.0.1:0".parse().unwrap(),
                login_issuer: None,
                login_audience: None,
                login_postgres_url: Some(
                    "postgres://login:login-secret-value@db.example/codehub".to_owned(),
                ),
                login_postgres_pool_size: 1,
                login_key_file: None,
                login_key_id: None,
                login_introspection_client_id: None,
                login_introspection_client_secret: Some("login-introspection-secret".to_owned()),
                login_access_token_lifetime: 3_600,
                login_request_timeout_seconds: 60,
                login_max_in_flight: crate::overload::DEFAULT_IN_FLIGHT,
                login_trusted_proxies: Vec::new(),
                login_web_redirect_uris: Vec::new(),
            }),
            web: Box::new(WebOptions {
                web_listen: "127.0.0.1:0".parse().unwrap(),
                web_public_url: None,
                web_api_url: None,
                web_root: PathBuf::from("/usr/share/codehub/web"),
                web_issuer: None,
                web_client_id: None,
                web_client_auth: crate::web::WebClientAuth::None,
                web_client_signer: None,
                web_client_key_file: None,
                web_client_key_id: None,
                web_client_transit_key: None,
                web_scope: "openid offline_access".to_owned(),
                web_resource: None,
                web_audience: None,
                web_sealer: None,
                web_key_file: None,
                web_transit_key: "codehub-web".to_owned(),
                web_session_lifetime_seconds: 43_200,
                web_garam_url: None,
            }),
            owed_checks: OwedChecksOptions {
                owed_checks_grace_seconds: 1,
            },
            landing: LandingOptions {
                landing_attempts: LandingAttempts::DEFAULT,
            },
            expiry: ExpiryOptions {
                workspace_idle_days: 30,
            },
            retention: RetentionOptions {
                deletion_retention_seconds: 1,
            },
            runner: RunnerOptions {
                runner_claim_hold: 1,
                runner_heartbeat_interval: NonZeroU32::MIN,
                runner_lease: NonZeroU32::MIN.saturating_add(1),
            },
            runner_mtls: Box::default(),
            runner_registration: RunnerRegistrationOptions::default(),
            objects: ObjectOptions {
                s3_endpoint: "http://objects.example:9000".to_owned(),
                s3_region: "eu-test-1".to_owned(),
                s3_bucket: "bucket-visible".to_owned(),
                s3_access_key: "access-visible".to_owned(),
                s3_secret_key: "s3-secret-value".to_owned(),
                max_object_size: 1,
                max_file_size: 1,
                grant_expiry_seconds: 1,
            },
            identity: IdentityOptions {
                identity: Identity::Introspection,
                oidc_issuer: Some("http://issuer.example".to_owned()),
                oidc_audience: Some("audience-visible".to_owned()),
                jwks_min_refetch_seconds: 1,
                introspection_endpoint: Some("http://issuer.example/introspect".to_owned()),
                introspection_client_id: Some("introspection-client-visible".to_owned()),
                introspection_client_secret: Some("introspection-secret-value".to_owned()),
                introspection_issuer: Some("http://issuer.example".to_owned()),
                introspection_audience: Some("introspection-audience-visible".to_owned()),
            },
            authorisation: AuthorisationOptions {
                authorisation: Authorisation::Authzen,
                authzen_url: Some("http://pdp.example".to_owned()),
                authzen_evaluations: false,
                authzen_answer_limit_seconds: 60,
            },
            authzen: AuthzenClientOptions {
                authzen_token_endpoint: Some("http://issuer.example/token".to_owned()),
                authzen_client_id: Some("authzen-client-visible-{organisation}".to_owned()),
                authzen_profile: AuthzenProfile::Plain,
                authzen_client_authentication: AuthzenClientAuthentication::PrivateKeyJwt,
                authzen_signer: SignerKind::File,
                authzen_key_file: Some(key_file()),
                authzen_transit_key: None,
                authzen_token_ca_file: None,
                authzen_ca_file: None,
                authzen_key_id: Some("authzen-kid-visible".to_owned()),
                authzen_issuer: Some("http://garam.example".to_owned()),
                authzen_audience: Some("authzen-audience-visible".to_owned()),
                transit: TransitOptions {
                    transit_addr: Some("https://openbao.example:8200".to_owned()),
                    transit_mount: "transit".to_owned(),
                    transit_auth_path: "kubernetes".to_owned(),
                    transit_role: Some("codehub-transit".to_owned()),
                    transit_token_file: PathBuf::from(SERVICE_ACCOUNT_TOKEN),
                    transit_ca_file: None,
                },
            },
            secrets: SecretsOptions {
                secrets_sealer: SealerKind::None,
                secrets_key_file: None,
                secrets_transit_key: "codehub-secrets".to_owned(),
            },
            job_tokens: JobTokenOptions {
                job_token_issuer: None,
                job_token_audience: None,
                job_token_lifetime_seconds: 300,
                job_token_signer: SignerKind::File,
                job_token_key_file: None,
                job_token_transit_key: "codehub-job".to_owned(),
            },
            directory: DirectoryOptions {
                directory_changes: DirectoryChangesMode::None,
                directory_garam_url: Some("http://garam-visible.example".to_owned()),
            },
            delivery: DeliveryOptions {
                directory_delivery_wait: 2,
            },
            registry: RegistryOptions::default(),
            npm: NpmOptions::default(),
            purge: PurgeOptions {
                abandoned_import_days: 7,
            },
            backup: Box::new(BackupOptions {
                backup_destination: Some("s3://backups/codehub".parse().unwrap()),
                backup_interval_hours: 24,
                backup_increments: 30,
                backup_retention_days: Some(30),
                destination: BundleDestinationOptions {
                    bundle_s3_endpoint: None,
                    bundle_s3_region: None,
                    bundle_s3_access_key: Some("bundle-access-visible".to_owned()),
                    bundle_s3_secret_key: Some("bundle-secret-value".to_owned()),
                },
            }),
            collection: CollectionOptions {
                collection_enabled: true,
                collection_interval_hours: 24,
                collection_grace_days: 7,
            },
            image_removal: ImageRemovalOptions::default(),
            overload: OverloadOptions {
                rate_limit_per_second: NonZeroU32::MIN,
                rate_limit_burst: NonZeroU32::MIN,
                rate_limit_scope: RateScope::Process,
                accept_rate_per_second: NonZeroU32::MIN,
                accept_rate_burst: NonZeroU32::MIN,
                max_body_size: NonZeroUsize::MIN,
                request_timeout_seconds: 1,
                max_in_flight: NonZeroUsize::MIN,
                file_registration_concurrency: NonZeroUsize::MIN,
                identity_timeout_seconds: 1,
                objects: ObjectTimeoutOptions {
                    s3_connect_timeout_seconds: 1,
                    s3_timeout_seconds: 1,
                },
            },
            timing: TimingOptions {
                authzen_timeout_seconds: 1,
                shutdown_deadline_seconds: 1,
            },
        }
    }

    /// The options of `all` that `args` parse to, given after the program's name alone.
    fn parse(args: &[&str]) -> AllOptions {
        let args = ["codehub"].into_iter().chain(args.iter().copied());
        match Cli::try_from_args(args.map(OsString::from)).unwrap().role {
            Role::All(options) => options,
            other @ (Role::Api(_)
            | Role::RunnerApi(_)
            | Role::Worker(_)
            | Role::Migrate(_)
            | Role::Bundle(_)
            | Role::Login(_)
            | Role::LoginInviteAdmin(_)
            | Role::Web(_)
            | Role::Bucket(_)) => {
                panic!("not the all role: {other:?}")
            }
        }
    }

    #[test]
    fn takes_an_empty_public_endpoint_of_the_object_store_as_none() {
        let required = [
            "--postgres-url=postgres://db.example/codehub",
            "--s3-endpoint=http://objects.example:9000",
            "--s3-region=eu-test-1",
            "--s3-bucket=bucket",
            "--s3-access-key=access",
            "--s3-secret-key=secret",
        ];
        let unset = parse(&required);
        let empty = parse(&[&required[..], &["--s3-public-endpoint="]].concat());
        let given = parse(
            &[
                &required[..],
                &["--s3-public-endpoint=https://objects.example"],
            ]
            .concat(),
        );

        assert_eq!(unset.public_objects.endpoint(), None);
        assert_eq!(empty.public_objects.endpoint(), None);
        assert_eq!(
            given.public_objects.endpoint(),
            Some("https://objects.example")
        );
    }

    #[test]
    fn refuses_one_public_key_without_the_other_and_the_keys_without_the_public_endpoint() {
        let required = [
            "--postgres-url=postgres://db.example/codehub",
            "--s3-endpoint=http://objects.example:9000",
            "--s3-region=eu-test-1",
            "--s3-bucket=bucket",
            "--s3-access-key=access",
            "--s3-secret-key=secret",
        ];
        let endpoint = "--s3-public-endpoint=https://objects.example";
        let access = "--s3-public-access-key=outside";
        let secret = "--s3-public-secret-key=outside-secret-value";
        let selected = |extra: &[&str]| {
            let options = parse(&[&required[..], extra].concat());
            options
                .public_objects
                .select()
                .map(|public| {
                    public.map(|public| {
                        (
                            public.endpoint.to_owned(),
                            public.keys.map(|keys| {
                                (keys.access_key.to_owned(), keys.secret_key.to_owned())
                            }),
                        )
                    })
                })
                .map_err(|error| error.to_string())
        };
        let apart = "CODEHUB_S3_PUBLIC_ACCESS_KEY and CODEHUB_S3_PUBLIC_SECRET_KEY are given \
                     together or not at all";
        let alone = "CODEHUB_S3_PUBLIC_ACCESS_KEY and CODEHUB_S3_PUBLIC_SECRET_KEY sign only the \
                     grants for CODEHUB_S3_PUBLIC_ENDPOINT, which is not given";
        assert_eq!(selected(&[endpoint, access]), Err(apart.to_owned()));
        assert_eq!(selected(&[endpoint, secret]), Err(apart.to_owned()));
        assert_eq!(
            selected(&[endpoint, access, "--s3-public-secret-key="]),
            Err(apart.to_owned())
        );
        assert_eq!(selected(&[access, secret]), Err(alone.to_owned()));
        assert_eq!(
            selected(&["--s3-public-endpoint=", access, secret]),
            Err(alone.to_owned())
        );

        // The controls: both keys with the endpoint are taken, and neither leaves the store's own.
        assert_eq!(
            selected(&[endpoint, access, secret]),
            Ok(Some((
                "https://objects.example".to_owned(),
                Some(("outside".to_owned(), "outside-secret-value".to_owned()))
            )))
        );
        assert_eq!(
            selected(&[endpoint]),
            Ok(Some(("https://objects.example".to_owned(), None)))
        );
        assert_eq!(selected(&[]), Ok(None));
    }

    #[test]
    fn leaves_access_evaluations_off_by_default_and_turns_them_on_by_flag() {
        let required = [
            "--postgres-url=postgres://db.example/codehub",
            "--s3-endpoint=http://objects.example:9000",
            "--s3-region=eu-test-1",
            "--s3-bucket=bucket",
            "--s3-access-key=access",
            "--s3-secret-key=secret",
        ];

        let default = parse(&required);
        let on = parse(&[&required[..], &["--authzen-evaluations"]].concat());

        assert_eq!(default.authorisation.answer_limit(), Duration::from_mins(1));
        assert!(!default.authorisation.authzen_evaluations);
        assert!(on.authorisation.authzen_evaluations);
    }

    #[test]
    fn uses_an_answer_for_60_seconds_unless_told_and_for_5_minutes_at_most() {
        let limited = |limit: &[&str]| {
            let required = [
                "all",
                "--postgres-url=postgres://db.example/codehub",
                "--s3-endpoint=http://objects.example:9000",
                "--s3-region=eu-test-1",
                "--s3-bucket=bucket",
                "--s3-access-key=access",
                "--s3-secret-key=secret",
            ];
            Cli::try_from_args(command_line(&[&required[..], limit].concat()))
        };
        for refused in ["0", "301"] {
            let given = format!("--authzen-answer-limit-seconds={refused}");
            assert!(limited(&[&given]).is_err(), "{refused}");
        }
        // The control: both ends of the range are taken.
        for taken in ["1", "300"] {
            let given = format!("--authzen-answer-limit-seconds={taken}");
            assert!(limited(&[&given]).is_ok(), "{taken}");
        }
    }

    #[test]
    fn collects_by_default_and_stops_where_given_false() {
        let required = [
            "--postgres-url=postgres://db.example/codehub",
            "--s3-endpoint=http://objects.example:9000",
            "--s3-region=eu-test-1",
            "--s3-bucket=bucket",
            "--s3-access-key=access",
            "--s3-secret-key=secret",
        ];

        let default = parse(&required);
        let off = parse(&[&required[..], &["--collection-enabled=false"]].concat());
        let on = parse(&[&required[..], &["--collection-enabled", "true"]].concat());

        assert!(default.collection.collection_enabled);
        assert!(!off.collection.collection_enabled);
        assert!(on.collection.collection_enabled);
    }

    #[test]
    fn claims_the_bucket_with_the_database_and_the_object_stores_settings() {
        let line = command_line(&[
            "bucket",
            "claim",
            "--postgres-url=postgres://db.example/codehub",
            "--s3-endpoint=http://objects.example:9000",
            "--s3-region=eu-test-1",
            "--s3-bucket=bucket",
            "--s3-access-key=access",
            "--s3-secret-key=secret",
        ]);
        let Role::Bucket(BucketOptions {
            command: BucketCommand::Claim(options),
        }) = Cli::try_from_args(line).unwrap().role
        else {
            panic!("not bucket claim");
        };
        assert_eq!(options.deployment.objects.s3_bucket, "bucket");
        assert_eq!(
            options.deployment.database.postgres_url,
            "postgres://db.example/codehub"
        );
        assert!(!options.take_over);
        let taking = command_line(&[
            "bucket",
            "claim",
            "--take-over",
            "--postgres-url=postgres://db.example/codehub",
            "--s3-endpoint=http://objects.example:9000",
            "--s3-region=eu-test-1",
            "--s3-bucket=bucket",
            "--s3-access-key=access",
            "--s3-secret-key=secret",
        ]);
        let Role::Bucket(BucketOptions {
            command: BucketCommand::Claim(taking),
        }) = Cli::try_from_args(taking).unwrap().role
        else {
            panic!("not bucket claim");
        };
        assert!(taking.take_over);

        // Without the object store's settings it is refused.
        let missing = command_line(&[
            "bucket",
            "claim",
            "--postgres-url=postgres://db.example/codehub",
        ]);
        assert!(Cli::try_from_args(missing).is_err());
    }

    #[test]
    fn refuses_a_pool_of_one_connection_on_which_a_check_of_the_mark_cannot_run() {
        let pool = |size: &str| {
            command_line(&[
                "migrate",
                "--postgres-url=postgres://db.example/codehub",
                &format!("--postgres-pool-size={size}"),
            ])
        };
        assert!(Cli::try_from_args(pool("1")).is_err());
        // The control: two connections are enough.
        assert!(Cli::try_from_args(pool("2")).is_ok());
    }

    /// The command line of `words`, after the program's name.
    fn command_line(words: &[&str]) -> Vec<OsString> {
        ["codehub"]
            .iter()
            .chain(words)
            .map(OsString::from)
            .collect()
    }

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
    fn takes_zots_spiffe_id_only_beside_the_registry_url_and_the_svids_files() {
        let worker = |id: &str, extra: &[&str]| {
            let id = format!("--registry-spiffe-id={id}");
            let mut words = vec![
                "worker",
                "--postgres-url=postgres://db.example/codehub",
                "--s3-endpoint=http://objects.example:9000",
                "--s3-region=eu-test-1",
                "--s3-bucket=bucket",
                "--s3-access-key=access",
                "--s3-secret-key=secret",
                &id,
            ];
            words.extend(extra);
            Cli::try_from_args(command_line(&words)).is_ok()
        };
        let zot = "spiffe://example.org/zot";
        let url = "--registry-url=https://zot.example";
        let all = [
            url,
            "--spiffe-certificate=/svid.pem",
            "--spiffe-key=/key.pem",
            "--spiffe-bundle=/bundle.pem",
        ];
        assert!(!worker(zot, &all[1..]));
        assert!(!worker(zot, &all[..1]));
        assert!(!worker(zot, &all[..2]));
        assert!(!worker("https://zot.example", &all));
        // The control: all of them, with a SPIFFE ID.
        assert!(worker(zot, &all));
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
    fn workspaces_expire_after_thirty_days_unless_set_and_never_at_zero() {
        let idle = |words: &[&str]| {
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
            match Cli::try_from_args(line).map(|cli| cli.role) {
                Ok(Role::Worker(options)) => Some(options.expiry.idle()),
                _ => None,
            }
        };

        assert_eq!(
            idle(&[]),
            Some(Some(Duration::from_secs(30 * 24 * 60 * 60)))
        );
        assert_eq!(idle(&["--workspace-idle-days=0"]), Some(None));
        assert_eq!(idle(&["--workspace-idle-days=36501"]), None);
    }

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

    /// The words of an `api` command line that parses, followed by `extra`.
    fn api_line(extra: &[&str]) -> Vec<OsString> {
        let words = [
            "api",
            "--postgres-url=postgres://db.example/codehub",
            "--s3-endpoint=http://objects.example:9000",
            "--s3-region=eu-test-1",
            "--s3-bucket=bucket",
            "--s3-access-key=access",
            "--s3-secret-key=secret",
            "--oidc-issuer=http://issuer.example",
            "--oidc-audience=audience",
        ];
        command_line(&[&words[..], extra].concat())
    }

    /// The message refusing `line` in an environment where only `set` is set, empty where it
    /// parses.
    fn refused_in(line: Vec<OsString>, set: Option<&str>) -> String {
        Cli::try_from_args_in(line, |variable| Some(variable) == set)
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default()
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
    fn refuses_the_removed_client_secret_authentication_by_name() {
        let message = refused_in(
            api_line(&["--authzen-client-authentication", "client-secret"]),
            None,
        );
        assert!(message.contains("'client-secret'"), "{message}");
        assert!(
            message.contains("--authzen-client-authentication"),
            "{message}"
        );
        // The control: the one way left is taken.
        assert_eq!(
            refused_in(
                api_line(&["--authzen-client-authentication", "private-key-jwt"]),
                None
            ),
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
    fn redacts_a_password_given_as_a_query_parameter() {
        let shown = redact_url("postgres://db.example/codehub?sslmode=require&password=qp-secret");
        assert!(!shown.contains("qp-secret"), "{shown}");
        assert_eq!(
            shown,
            "postgres://db.example/codehub?sslmode=require&password=<redacted>"
        );
    }

    #[test]
    fn redacts_a_password_holding_an_unencoded_delimiter() {
        assert_eq!(
            redact_url("postgres://u:p#w@h/db"),
            "postgres://u:<redacted>@h/db"
        );
        assert_eq!(
            redact_url("postgres://u:p/w@h/db"),
            "postgres://u:<redacted>@h/db"
        );
        assert_eq!(
            redact_url("postgres://u:p?w@h/db"),
            "postgres://u:<redacted>@h/db"
        );
    }

    #[test]
    fn keeps_a_url_without_a_password_and_redacts_one_that_does_not_parse() {
        assert_eq!(
            redact_url("postgres://dbuser@db.example/codehub"),
            "postgres://dbuser@db.example/codehub"
        );
        assert_eq!(redact_url("not a url with pw-secret"), "<redacted>");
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

    /// A change to the settings of a case.
    type Change = fn(&mut AllOptions);

    /// The message `select` refuses `config` with after `change`, none where it selects.
    fn refusal(change: impl FnOnce(&mut AllOptions)) -> Option<String> {
        let mut config = config("postgres://db.example/codehub");
        change(&mut config);
        config
            .serving()
            .select()
            .err()
            .map(|error| error.to_string())
    }

    /// Settings of the `grn` profile, delivering to garam.
    fn grn(config: &mut AllOptions) {
        config.authzen.authzen_profile = AuthzenProfile::Grn;
        config.authzen.authzen_key_file = Some(key_file());
        config.directory.directory_changes = DirectoryChangesMode::Garam;
    }

    /// Settings of the `grn` profile whose assertions a Transit key signs.
    fn transit(config: &mut AllOptions) {
        grn(config);
        config.authzen.authzen_key_file = None;
        config.authzen.authzen_key_id = None;
        config.authzen.authzen_signer = SignerKind::Transit;
        config.authzen.authzen_transit_key = Some("codehub-authzen".to_owned());
        config.authzen.transit.transit_addr = Some("https://openbao.openbao:8200".to_owned());
        config.authzen.transit.transit_role = Some("codehub-transit".to_owned());
    }

    #[test]
    fn names_the_setting_a_transit_signer_lacks() {
        // The control: the complete Transit settings are accepted, and name no key file.
        assert_eq!(refusal(transit), None);
        let cases: [(&str, Change, &str); 3] = [
            (
                "transit key",
                |config| {
                    transit(config);
                    config.authzen.authzen_transit_key = None;
                },
                "--authzen-transit-key (CODEHUB_AUTHZEN_TRANSIT_KEY)",
            ),
            (
                "transit address",
                |config| {
                    transit(config);
                    config.authzen.transit.transit_addr = None;
                },
                "--transit-addr (CODEHUB_TRANSIT_ADDR)",
            ),
            (
                "transit role",
                |config| {
                    transit(config);
                    config.authzen.transit.transit_role = None;
                },
                "--transit-role (CODEHUB_TRANSIT_ROLE)",
            ),
        ];
        for (case, change, setting) in cases {
            let message = refusal(change).unwrap_or_default();
            assert!(message.contains(setting), "{case}: {message}");
        }
    }

    #[test]
    fn refuses_a_transit_signer_beside_a_key_file() {
        assert_eq!(refusal(transit), None);
        let cases: [(&str, Change, &str); 2] = [
            (
                "a key file",
                |config| {
                    transit(config);
                    config.authzen.authzen_key_file = Some(key_file());
                },
                "CODEHUB_AUTHZEN_KEY_FILE goes with CODEHUB_AUTHZEN_SIGNER=file, not transit",
            ),
            (
                "a key id",
                |config| {
                    transit(config);
                    config.authzen.authzen_key_id = Some("k1".to_owned());
                },
                "CODEHUB_AUTHZEN_KEY_ID names a key file; \
                 CODEHUB_AUTHZEN_SIGNER=transit names its keys by thumbprint",
            ),
        ];
        for (case, change, expected) in cases {
            assert_eq!(refusal(change).as_deref(), Some(expected), "{case}");
        }
    }

    /// A readable file in the temporary directory, written once so that parallel tests read it
    /// whole.
    fn key_file() -> PathBuf {
        static PATH: OnceLock<PathBuf> = OnceLock::new();
        PATH.get_or_init(|| {
            let path = std::env::temp_dir().join(format!("codehub-key-{}.pem", std::process::id()));
            std::fs::write(&path, "key-bytes").unwrap();
            path
        })
        .clone()
    }

    #[test]
    fn a_lease_must_exceed_the_heartbeat_interval() {
        let at = |lease: u32| {
            refusal(|config| {
                config.runner.runner_heartbeat_interval = NonZeroU32::MIN.saturating_add(4);
                config.runner.runner_lease = NonZeroU32::new(lease).unwrap();
            })
        };
        for lease in [1, 4, 5] {
            let message = at(lease).unwrap_or_default();
            assert!(
                message.contains("CODEHUB_RUNNER_LEASE"),
                "{lease}: {message}"
            );
        }
        assert_eq!(at(6), None);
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
    fn selects_job_tokens_only_where_an_issuer_is_given() {
        let key = std::env::temp_dir().join(format!("codehub-job-key-{}", std::process::id()));
        std::fs::write(&key, b"job key").unwrap();
        let tokens = |change: &dyn Fn(&mut JobTokenOptions)| {
            let mut config = config("postgres://db.example/codehub");
            change(&mut config.job_tokens);
            config
                .serving()
                .select()
                .map(|selection| selection.job_tokens)
        };
        let on = |tokens: &mut JobTokenOptions| {
            tokens.job_token_issuer = Some("https://codehub.example".to_owned());
            tokens.job_token_audience = Some("sts.example".to_owned());
            tokens.job_token_key_file = Some(key.clone());
        };

        assert!(matches!(tokens(&|_| {}), Ok(None)));
        assert!(matches!(
            tokens(&on),
            Ok(Some(JobTokenMode { ref issuer, ref audience, lifetime: 300, signer: SignerMode::File { ref pem, kid: None } }))
                if issuer == "https://codehub.example" && audience == "sts.example" && pem == b"job key"
        ));
        assert!(matches!(
            tokens(&|tokens| {
                on(tokens);
                tokens.job_token_key_file = None;
                tokens.job_token_signer = SignerKind::Transit;
            }),
            Ok(Some(JobTokenMode { signer: SignerMode::Transit { ref key, .. }, .. })) if key == "codehub-job"
        ));
        std::fs::remove_file(&key).unwrap();
    }

    #[test]
    fn refuses_a_job_token_issuer_the_server_accepts_tokens_of() {
        let refusal = |issuer: &str| {
            let mut config = config("postgres://db.example/codehub");
            config.job_tokens.job_token_issuer = Some(issuer.to_owned());
            config.job_tokens.job_token_audience = Some("sts.example".to_owned());
            config.job_tokens.job_token_signer = SignerKind::Transit;
            config
                .serving()
                .select()
                .err()
                .map(|error| error.to_string())
        };
        let accepted = "CODEHUB_JOB_TOKEN_ISSUER may not be the issuer of the tokens the server \
                        accepts (CODEHUB_OIDC_ISSUER or CODEHUB_INTROSPECTION_ISSUER), such as the \
                        login module's";
        // The fixture's server accepts the tokens of http://issuer.example.
        assert_eq!(refusal("http://issuer.example").as_deref(), Some(accepted));
        // The control: another issuer is taken.
        assert_eq!(refusal("http://codehub.example"), None);
        let bare = "CODEHUB_JOB_TOKEN_ISSUER is an http or https URL with a host and nothing \
                    after it, not even a slash";
        for issuer in [
            "http://issuer.example/",
            "https://codehub.example/jobs",
            "https://codehub.example?x",
            "codehub.example",
            "https://",
        ] {
            assert_eq!(refusal(issuer).as_deref(), Some(bare), "{issuer}");
        }
    }

    #[test]
    fn refuses_a_job_token_issuer_that_is_the_login_issuer() {
        let refusal = |login: &str| {
            let mut config = config("postgres://db.example/codehub");
            config.login.login_issuer = Some(login.to_owned());
            config.job_tokens.job_token_issuer = Some("https://codehub.example".to_owned());
            config.job_tokens.job_token_audience = Some("sts.example".to_owned());
            config.job_tokens.job_token_signer = SignerKind::Transit;
            config
                .serving()
                .select()
                .err()
                .map(|error| error.to_string())
        };
        let same = "CODEHUB_JOB_TOKEN_ISSUER may not be CODEHUB_LOGIN_ISSUER: each issuer \
                    publishes a discovery document of its own";
        assert_eq!(refusal("https://codehub.example").as_deref(), Some(same));
        assert_eq!(refusal("https://codehub.example/").as_deref(), Some(same));
        // The control: a login module of another issuer starts.
        assert_eq!(refusal("https://login.codehub.example"), None);
    }

    #[test]
    fn refuses_a_job_token_key_that_is_the_authzen_clients_or_the_registrys() {
        let dir =
            std::env::temp_dir().join(format!("codehub-shared-job-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = |name: &str, body: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, body).unwrap();
            path
        };
        let job = key("job.pem", b"job key");
        let copy = key("copy.pem", b"job key");
        let other = key("other.pem", b"another key");
        let selected = |change: &dyn Fn(&mut AllOptions)| {
            let mut config = config("postgres://db.example/codehub");
            config.job_tokens.job_token_issuer = Some("https://codehub.example".to_owned());
            config.job_tokens.job_token_audience = Some("sts.example".to_owned());
            config.job_tokens.job_token_key_file = Some(job.clone());
            change(&mut config);
            config
                .serving()
                .select()
                .map(|_| ())
                .map_err(|error| error.to_string())
        };
        let shared = Err(
            "the job token key is a key of its own: CODEHUB_JOB_TOKEN_KEY_FILE may not hold the \
             key of CODEHUB_AUTHZEN_KEY_FILE or CODEHUB_REGISTRY_KEY_FILE"
                .to_owned(),
        );

        assert_eq!(
            selected(&|config| config.authzen.authzen_key_file = Some(job.clone())),
            shared,
            "the AuthZEN client's file"
        );
        assert_eq!(
            selected(&|config| config.registry.registry_key_file = Some(copy.clone())),
            shared,
            "a copy of the job key as the registry's file"
        );
        // The controls: keys of their own are taken.
        assert_eq!(
            selected(&|config| {
                config.authzen.authzen_key_file = Some(other.clone());
                config.registry.registry_key_file = Some(other.clone());
            }),
            Ok(())
        );
        std::fs::remove_dir_all(&dir).unwrap();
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

    #[test]
    fn refuses_job_token_settings_without_an_issuer_or_without_their_key() {
        for (case, change) in [
            (
                "an audience alone",
                (|tokens: &mut JobTokenOptions| {
                    tokens.job_token_audience = Some("sts.example".to_owned());
                }) as fn(&mut JobTokenOptions),
            ),
            ("a key file alone", |tokens: &mut JobTokenOptions| {
                tokens.job_token_key_file = Some(PathBuf::from("/keys/job.pem"));
            }),
            (
                "an issuer without an audience",
                |tokens: &mut JobTokenOptions| {
                    tokens.job_token_issuer = Some("https://codehub.example".to_owned());
                    tokens.job_token_signer = SignerKind::Transit;
                },
            ),
            ("file without a key file", |tokens: &mut JobTokenOptions| {
                tokens.job_token_issuer = Some("https://codehub.example".to_owned());
                tokens.job_token_audience = Some("sts.example".to_owned());
            }),
            ("a key file with transit", |tokens: &mut JobTokenOptions| {
                tokens.job_token_issuer = Some("https://codehub.example".to_owned());
                tokens.job_token_audience = Some("sts.example".to_owned());
                tokens.job_token_signer = SignerKind::Transit;
                tokens.job_token_key_file = Some(PathBuf::from("/keys/job.pem"));
            }),
        ] {
            let mut config = config("postgres://db.example/codehub");
            change(&mut config.job_tokens);
            assert!(config.serving().select().is_err(), "{case}");
        }
    }

    #[test]
    fn selects_the_job_secrets_sealer_and_refuses_a_key_file_it_does_not_use() {
        let sealer = |change: fn(&mut SecretsOptions)| {
            let mut config = config("postgres://db.example/codehub");
            change(&mut config.secrets);
            config.serving().select().map(|selection| selection.sealer)
        };
        assert!(matches!(sealer(|_| {}), Ok(SealerMode::None)));
        assert!(matches!(
            sealer(|secrets| {
                secrets.secrets_sealer = SealerKind::File;
                secrets.secrets_key_file = Some(PathBuf::from("/keys/secrets.key"));
            }),
            Ok(SealerMode::File(path)) if path.as_path() == std::path::Path::new("/keys/secrets.key")
        ));
        assert!(matches!(
            sealer(|secrets| secrets.secrets_sealer = SealerKind::Transit),
            Ok(SealerMode::Transit { ref key, ref settings, .. })
                if key == "codehub-secrets" && settings.role == "codehub-transit"
        ));
        for (case, change) in [
            (
                "file without a key file",
                (|secrets: &mut SecretsOptions| {
                    secrets.secrets_sealer = SealerKind::File;
                }) as fn(&mut SecretsOptions),
            ),
            ("a key file with none", |secrets: &mut SecretsOptions| {
                secrets.secrets_key_file = Some(PathBuf::from("/keys/secrets.key"));
            }),
            ("a key file with transit", |secrets: &mut SecretsOptions| {
                secrets.secrets_sealer = SealerKind::Transit;
                secrets.secrets_key_file = Some(PathBuf::from("/keys/secrets.key"));
            }),
        ] {
            assert!(sealer(change).is_err(), "{case}");
        }
    }

    #[test]
    fn names_codehubs_installation_in_the_grn_profile_unless_a_client_id_is_set() {
        let cases = [
            (None, "grn:{organisation}/iam/installation/codehub"),
            (
                Some("grn:{organisation}/iam/service/codehub"),
                "grn:{organisation}/iam/service/codehub",
            ),
        ];
        for (set, expected) in cases {
            let mut config = config("postgres://db.example/codehub");
            grn(&mut config);
            config.authzen.authzen_client_id = set.map(str::to_owned);

            let Ok(Selection {
                authorisation: AuthorisationMode::Authzen(mode),
                ..
            }) = config.serving().select()
            else {
                panic!("the settings with the client id {set:?} were refused");
            };
            assert!(
                matches!(
                    mode.authentication,
                    ClientAuthentication { ref client_id_template, .. }
                        if client_id_template == expected
                ),
                "{set:?}"
            );
        }
    }

    #[test]
    fn reads_the_key_file_and_names_one_it_cannot_read() {
        let mut config = config("postgres://db.example/codehub");
        grn(&mut config);
        let Ok(Selection {
            authorisation: AuthorisationMode::Authzen(mode),
            ..
        }) = config.serving().select()
        else {
            panic!("the readable key file was refused");
        };
        assert!(matches!(
            mode.authentication,
            ClientAuthentication {
                signer: SignerMode::File { ref pem, .. },
                ..
            } if pem == b"key-bytes"
        ));

        let missing = std::env::temp_dir().join("codehub-no-such-key-file.pem");
        assert!(!missing.exists(), "{} exists", missing.display());
        config.authzen.authzen_key_file = Some(missing.clone());
        let Some(Error::KeyFile(path, _)) = config.serving().select().err() else {
            panic!("the missing key file was accepted");
        };
        assert_eq!(path, missing);
    }

    /// A file in the temporary directory named for this test, holding `contents`.
    fn written(name: &str, contents: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("codehub-{name}-{}", std::process::id()));
        std::fs::write(&path, contents).unwrap();
        path
    }

    /// Sets the path of one CA setting.
    type Setter = fn(&mut AllOptions, PathBuf);

    #[test]
    fn reads_each_ca_file_and_refuses_one_it_cannot_use() {
        let certificates = format!(
            "{}{}",
            test_support::tls::Authority::new("first").pem(),
            test_support::tls::Authority::new("second").pem()
        );
        let readable = written("ca-readable.pem", &certificates);
        let empty = written("ca-empty.pem", "no certificate here\n");
        let missing = std::env::temp_dir().join("codehub-no-such-ca-file.pem");
        assert!(!missing.exists(), "{} exists", missing.display());

        let set: [(&str, Setter); 2] = [
            ("CODEHUB_AUTHZEN_TOKEN_CA_FILE", |config, path| {
                config.authzen.authzen_token_ca_file = Some(path);
            }),
            ("CODEHUB_AUTHZEN_CA_FILE", |config, path| {
                config.authzen.authzen_ca_file = Some(path);
            }),
        ];
        for (setting, set) in set {
            // The control: a readable file of two certificates is accepted, and unset is too.
            let mut config = config("postgres://db.example/codehub");
            grn(&mut config);
            assert_eq!(refusal(grn), None);
            set(&mut config, readable.clone());
            assert!(config.serving().select().is_ok(), "{setting}");
            assert!(
                select_delivery(&config.authzen, &config.directory).is_ok(),
                "{setting}"
            );

            for (path, reason) in [(&missing, "No such file"), (&empty, "no certificate")] {
                set(&mut config, path.clone());
                let selected = config.serving().select().err().map(|e| e.to_string());
                let delivered = select_delivery(&config.authzen, &config.directory)
                    .err()
                    .map(|e| e.to_string());
                for message in [selected, delivered] {
                    let message = message.unwrap_or_default();
                    assert!(
                        message.contains(setting)
                            && message.contains(&path.display().to_string())
                            && message.contains(reason),
                        "{setting}: {message}"
                    );
                }
            }
        }
    }

    #[test]
    fn selects_who_administers_members_by_the_authorisation_mode() {
        let administration = |change: Change| {
            let mut config = config("postgres://db.example/codehub");
            change(&mut config);
            config
                .serving()
                .select()
                .map(|selection| selection.administration)
                .ok()
        };
        assert_eq!(
            administration(|config| config.authorisation.authorisation = Authorisation::Postgres),
            Some(Administration::BuiltIn)
        );
        assert_eq!(
            administration(|config| config.authorisation.authorisation = Authorisation::Authzen),
            Some(Administration::External)
        );
    }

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
