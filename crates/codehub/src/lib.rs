//! The `codehub` server and its composition site: the one place that builds the adapters, hands
//! them to the use cases and serves the HTTP API over them (ADR 0024).

use std::fmt;
use std::io::Write;
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::response::IntoResponse;

use adapter_http::{ApiState, JobKeys, NpmRegistry, Pause, Publishing, RunnerSettings};
use adapter_jwt::JwtIdentityTokenIssuance;
use adapter_toml::TomlCheckDefinitions;

use adapter_authzen::AuthzenAuthorisationDecision;
use adapter_filesystem::FileKeySecretSealer;
#[cfg(feature = "garam")]
use adapter_garam::{GaramDirectoryChanges, GrnAuthorisationDecision};
use adapter_introspection::IntrospectionIdentityVerification;
use adapter_oidc::OidcIdentityVerification;
use adapter_openbao::TransitSecretSealer;
use adapter_postgres::{
    Database, DatabaseError, PostgresAuthorisationDecision, PostgresBacklog,
    PostgresBackupSchedule, PostgresCacheRefs, PostgresChangesetLog, PostgresCheckPlanning,
    PostgresCheckPositions, PostgresCollectionMarks, PostgresCommits, PostgresContentHolds,
    PostgresDerivedData, PostgresDirectoryOutbox, PostgresDirectoryPurge, PostgresDraftStore,
    PostgresInstallation, PostgresJobQueue, PostgresJobSecrets, PostgresLedger, PostgresMembership,
    PostgresOwedChecks, PostgresPackageIndex, PostgresPrincipalDirectory, PostgresRateAllowance,
    PostgresReleaseRefs, PostgresRepositoryDirectory, PostgresRunnerRegistry,
};
use adapter_s3::{S3ObjectStore, S3PackageTarballs, S3StoreMarker};
use app::domain::organisation::deletion::Retention;
use app::domain::organisation::spiffe::SpiffeGrants;
use app::domain::store::path::PathError;
use app::observability::Observed;
use app::port::driven::checks::backlog::Backlog;
use app::port::driven::checks::secret_sealer::SecretSealer;
use app::port::driven::organisation::authorisation_decision::{
    AuthorisationDecision, AuthorisationError,
};
use app::port::driven::organisation::bundle_store::BundleStoreError;
use app::port::driven::organisation::directory_changes::DirectoryChanges;
use app::port::driven::organisation::identity_verification::{IdentityError, IdentityVerification};
use app::port::driven::organisation::ownership::OwnershipError;
use app::port::driven::registry::package_tarballs::{PackageTarballs, PackageTarballsError};
use app::port::driven::registry::repository_images::RepositoryImages;
use app::port::driven::store::collection_marks::CollectionMarks;
use app::port::driven::store::incoming_uploads::IncomingUploads;
use app::port::driven::store::object_store::{ObjectStore, ObjectStoreError};
use app::port::driving::registry::registry_token::RegistryToken;
use app::use_case::assembly::{self, Assembly};
use app::use_case::checks::check_follower::CheckFollower;
use app::use_case::checks::check_statements::CheckStatements;
use app::use_case::checks::jobs::IdentityTokens;
use app::use_case::checks::post_land_checks::PostLandChecksAdapters;
use app::use_case::checks::secrets::JobSecretVault;
use app::use_case::environment::BackgroundEnvironment;
use app::use_case::ledger::landing_attempts::LandingAttempts;
use app::use_case::organisation::backups::Backups;
use app::use_case::organisation::export_bundle::ExportError;
use app::use_case::organisation::import_bundle::ImportError;
use app::use_case::organisation::ownership::{Claimed, NotOwned, Ownership};
use app::use_case::organisation::purge::Purger;
use app::use_case::organisation::relay::DirectoryRelay;
use app::use_case::registry::packages::{PackagesAdapters, PackagesService};
use app::use_case::store::collection::{CollectionPorts, Collections};
use app::use_case::store::large_files::LargeFileNaming;
use app::use_case::store::upload::{SweepPorts, UploadPorts, UploadSweep};
use app::use_case::workspaces::expiry::{ExpiryAdapters, WorkspaceExpiry};
use jwt_signer::{FileSigner, Signer, Transit, TransitSigner};
use login_adapter_postgres::LoginDatabaseError;
use oauth_client::{Authentication, InvalidClient, PinnedCa, TokenClient};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

mod access;
mod bundle;
mod checks;
mod database_timing;
mod ledger;
mod listen;
mod login_role;
mod mtls;
mod npm;
mod organisation;
mod overload;
mod postgres;
mod readiness;
mod redact;
mod registry;
mod settings;
mod signing;
mod store;
mod telemetry;
#[cfg(test)]
mod test_settings;
mod web;
mod workspaces;

pub use access::{
    Authorisation, AuthorisationOptions, AuthzenClientAuthentication, AuthzenClientOptions,
    AuthzenProfile, Identity, IdentityOptions,
};
use access::{AuthorisationMode, AuthzenMode, ClientAuthentication, IdentityMode};
pub use bundle::{
    BackupOptions, BundleBackupOptions, BundleCommand, BundleDeploymentOptions, BundleDestination,
    BundleDestinationOptions, BundleExportOptions, BundleImportOptions, BundleOptions,
};
pub use checks::{OwedChecksOptions, RunnerOptions, SealerKind, SecretsOptions};
use checks::{SealerMode, UNUSED_RUNNER};
pub use ledger::LandingOptions;
pub use listen::ListenOptions;
pub use login_role::{
    LoginInviteAdminOptions, LoginMigrationOptions, LoginOptions, LoginRoleOptions,
};
use mtls::SpiffeOptions;
pub use npm::{NpmError, NpmOptions};
pub use organisation::{DeliveryOptions, DirectoryChangesMode, DirectoryOptions, PurgeOptions};
use organisation::{UNUSED_DELIVERY_WAIT, select_delivery};
pub use overload::{ObjectTimeoutOptions, OverloadOptions, RateScope, TimingOptions};
pub use postgres::DatabaseOptions;
pub use postgres::{MigrationOptions, PostgresSettings, ReplicaOptions};
use readiness::Probe;
use registry::Signing;
pub use registry::{ImageRemovalOptions, RegistryError, RegistryOptions};
use settings::Serving;
pub use settings::{
    AllOptions, ApiOptions, Cli, MigrateOptions, Role, RunnerApiOptions, WorkerOptions,
};
use signing::SignerMode;
pub use signing::{SignerKind, TransitOptions};
use store::PublicObjects;
pub use store::{
    BucketClaimOptions, BucketCommand, BucketOptions, CollectionOptions, ObjectOptions,
};
use telemetry::Telemetry;
pub use telemetry::{BacklogOptions, LogFormat, TelemetryOptions};
pub use web::{WebOptions, WebRoleOptions, WebSealerKind};
pub use workspaces::ExpiryOptions;

/// Why the server did not start or stopped serving.
#[derive(Debug)]
pub enum Error {
    /// The database could not be reached or migrated.
    Database(DatabaseError),
    /// The object store could not be configured.
    ObjectStore(ObjectStoreError),
    /// Identity verification could not be configured.
    Identity(IdentityError),
    /// Authorisation could not be configured.
    Authorisation(AuthorisationError),
    /// A setting the selected identity or authorisation mode needs is missing; carries its flag
    /// and variable.
    MissingSetting(&'static str),
    /// Settings that cannot go together; carries what to change.
    IncompatibleSettings(&'static str),
    /// The file named by `CODEHUB_AUTHZEN_KEY_FILE` could not be read.
    KeyFile(PathBuf, std::io::Error),
    /// A file named by `CODEHUB_AUTHZEN_TOKEN_CA_FILE` or `CODEHUB_AUTHZEN_CA_FILE` could not be
    /// read or holds no certificate.
    CaFile {
        /// The variable that names the file.
        setting: &'static str,
        /// The file.
        path: PathBuf,
        /// Why it was refused.
        reason: String,
    },
    /// The AuthZEN client could not be built from its settings.
    Client(InvalidClient),
    /// The signer of the AuthZEN client's assertions could not be built; carries a description.
    Signer(String),
    /// The job secrets' sealer could not be built; carries a description that holds no key.
    Sealer(String),
    /// The job identity tokens' key could not be read or their signer built; carries a
    /// description that holds no key.
    JobTokens(String),
    /// The check definitions reader could not be built.
    Definitions(PathError),
    /// The garam directory adapter could not be built; carries a description.
    DirectoryChanges(String),
    /// The runner lease does not exceed the heartbeat interval; carries both, in seconds.
    RunnerLease {
        /// `CODEHUB_RUNNER_LEASE`.
        lease: NonZeroU32,
        /// `CODEHUB_RUNNER_HEARTBEAT_INTERVAL`.
        heartbeat: NonZeroU32,
    },
    /// The log, the trace export or the metrics could not be set up; carries a description.
    Telemetry(String),
    /// The registry token endpoint could not be configured.
    Registry(RegistryError),
    /// The npm registries could not be configured.
    Npm(NpmError),
    /// The store of the npm registries' tarballs could not be configured.
    PackageTarballs(PackageTarballsError),
    /// The object store's mark could not be configured.
    StoreMarker(OwnershipError),
    /// The bucket could not be marked as this installation's.
    NotOwned(NotOwned),
    /// The listening address could not be bound.
    Bind(SocketAddr, std::io::Error),
    /// Signal handlers could not be installed, the address read, the server run or a command's
    /// result written.
    Serve(std::io::Error),
    /// The bundle's destination could not be configured.
    BundleStore(BundleStoreError),
    /// The repository could not be exported.
    Export(ExportError),
    /// The bundle could not be imported.
    Import(ImportError),
    /// `bundle backup` was given no backup destination.
    NoBackupDestination,
    /// The repository could not be backed up; carries a description.
    Backup(String),
    /// A setting of the login module is refused; carries which and why.
    Login(String),
    /// The operator's command could not invite an admin; carries why.
    LoginInvitation(String),
    /// The web role's settings are refused, or it cannot be built (ADR 0127).
    Web(String),
    /// The login module's database could not be reached or schema `login` migrated.
    LoginDatabase(LoginDatabaseError),
    /// The runner API's SPIFFE mTLS could not be configured: its SVID, key or bundle cannot be
    /// used; carries a description.
    Spiffe(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(error) => error.fmt(f),
            Self::ObjectStore(error) => write!(f, "configuring the object store failed: {error}"),
            Self::Identity(error) => {
                write!(f, "configuring identity verification failed: {error}")
            }
            Self::Authorisation(error) => {
                write!(f, "configuring authorisation failed: {error}")
            }
            Self::MissingSetting(setting) => {
                write!(
                    f,
                    "the selected identity or authorisation mode needs {setting}"
                )
            }
            Self::IncompatibleSettings(reason) => f.write_str(reason),
            Self::KeyFile(path, error) => write!(
                f,
                "reading the key file {} named by CODEHUB_AUTHZEN_KEY_FILE failed: {error}",
                path.display()
            ),
            Self::CaFile {
                setting,
                path,
                reason,
            } => write!(
                f,
                "the CA file {} named by {setting} is refused: {reason}",
                path.display()
            ),
            Self::Client(error) => write!(
                f,
                "the AuthZEN client settings (CODEHUB_AUTHZEN_CLIENT_ID, \
                 CODEHUB_AUTHZEN_KEY_FILE) are invalid: {error}"
            ),
            Self::Signer(description) => write!(
                f,
                "the AuthZEN signer settings (CODEHUB_AUTHZEN_SIGNER, CODEHUB_AUTHZEN_KEY_FILE, \
                 CODEHUB_TRANSIT_*) are invalid: {description}"
            ),
            Self::Sealer(description) => write!(
                f,
                "the job secrets' sealer settings (CODEHUB_SECRETS_*, CODEHUB_TRANSIT_*) are \
                 invalid: {description}"
            ),
            Self::JobTokens(description) => write!(
                f,
                "the job identity token settings (CODEHUB_JOB_TOKEN_*, CODEHUB_TRANSIT_*) are \
                 invalid: {description}"
            ),
            Self::Definitions(error) => {
                write!(f, "configuring the check definitions failed: {error}")
            }
            Self::DirectoryChanges(description) => {
                write!(f, "configuring the directory changes failed: {description}")
            }
            Self::RunnerLease { lease, heartbeat } => write!(
                f,
                "CODEHUB_RUNNER_LEASE ({lease} s) must be greater than \
                 CODEHUB_RUNNER_HEARTBEAT_INTERVAL ({heartbeat} s)"
            ),
            Self::Telemetry(description) => {
                write!(f, "configuring telemetry failed: {description}")
            }
            Self::Registry(error) => error.fmt(f),
            Self::Npm(error) => error.fmt(f),
            Self::PackageTarballs(error) => {
                write!(f, "configuring the store of npm tarballs failed: {error}")
            }
            Self::StoreMarker(error) => {
                write!(f, "configuring the object store's mark failed: {error}")
            }
            Self::NotOwned(error) => write!(f, "the bucket was not marked: {error}"),
            Self::Bind(address, error) => write!(f, "binding {address} failed: {error}"),
            Self::Serve(error) => write!(f, "serving failed: {error}"),
            Self::BundleStore(error) => {
                write!(
                    f,
                    "configuring the bundle's destination failed: {}",
                    error.0
                )
            }
            Self::Export(error) => write!(f, "the export failed: {error}"),
            Self::Import(error) => write!(f, "the import failed: {error}"),
            Self::NoBackupDestination => write!(
                f,
                "no backup destination is given: set --backup-destination or \
                 CODEHUB_BACKUP_DESTINATION"
            ),
            Self::Backup(error) => write!(f, "the backup failed: {error}"),
            Self::Login(reason) => write!(f, "the login module's settings are refused: {reason}"),
            Self::LoginInvitation(reason) => write!(f, "no admin was invited: {reason}"),
            Self::Web(reason) => write!(f, "the web role's settings are refused: {reason}"),
            Self::LoginDatabase(error) => error.fmt(f),
            Self::Spiffe(description) => write!(
                f,
                "the runner API's SPIFFE mTLS (CODEHUB_SPIFFE_*) cannot be configured: \
                 {description}"
            ),
        }
    }
}

impl std::error::Error for Error {}

/// How long a claim that found no job waits before it looks again.
const CLAIM_RETRY_INTERVAL: Duration = Duration::from_millis(500);

/// Waits for `duration` on the server's runtime.
fn pause(duration: Duration) -> Pause {
    Box::pin(tokio::time::sleep(duration))
}

/// The system clock, in seconds since the Unix epoch.
fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        })
}

/// What a background task takes from the process: the system clock, the runtime's timer and
/// stderr.
struct ServerEnvironment {
    /// Starts each line the task logs.
    task: &'static str,
    /// The moment its monotonic time counts from.
    started: Instant,
}

impl ServerEnvironment {
    fn new(task: &'static str) -> Self {
        Self {
            task,
            started: Instant::now(),
        }
    }
}

impl BackgroundEnvironment for ServerEnvironment {
    fn now(&self) -> i64 {
        unix_now()
    }

    fn monotonic(&self) -> Duration {
        self.started.elapsed()
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send {
        tokio::time::sleep(duration)
    }

    fn log(&self, line: &str) {
        // Nowhere left to report a failed stderr write.
        let _ = writeln!(std::io::stderr(), "{}: {line}", self.task);
    }
}

/// Builds the identity verification `selection` names, fetching an issuer's key set no more than
/// once in `jwks_min_refetch`.
fn verifier(
    selection: IdentityMode<'_>,
    jwks_min_refetch: Duration,
    timeout: Duration,
) -> Result<Arc<dyn IdentityVerification>, Error> {
    match selection {
        IdentityMode::Oidc { issuer, audience } => {
            OidcIdentityVerification::new(issuer, audience, jwks_min_refetch, timeout).map(
                |verifier| {
                    Arc::new(Observed::new("identity", verifier)) as Arc<dyn IdentityVerification>
                },
            )
        }
        IdentityMode::Introspection {
            endpoint,
            client_id,
            client_secret,
            issuer,
            audience,
        } => IntrospectionIdentityVerification::new(
            endpoint,
            client_id,
            client_secret,
            issuer,
            audience,
            timeout,
        )
        .map(|verifier| {
            Arc::new(Observed::new("identity", verifier)) as Arc<dyn IdentityVerification>
        }),
    }
    .map_err(Error::Identity)
}

/// The adapters the authorisation mode selects: the decision point, and where directory changes go.
type Selected = (Arc<dyn AuthorisationDecision>, Arc<dyn DirectoryChanges>);

/// The token client and the signer of its assertions.
type TokenClientAndSigner = (Arc<TokenClient>, Arc<dyn Signer>);

/// Builds the token client the AuthZEN decision point and the garam directory changes share:
/// garam binds each token to an organisation, so the changes are sent under the `grn` profile's
/// clients (ADR 0043).
///
/// Returns the signer of its assertions beside it, so that the role publishing the signer's keys
/// shares it.
fn token_client(
    token_endpoint: &str,
    audience: Option<String>,
    authentication: ClientAuthentication,
    ca: Option<&PinnedCa>,
    timeout: Duration,
) -> Result<TokenClientAndSigner, Error> {
    let ClientAuthentication {
        client_id_template,
        issuer,
        signer,
    } = authentication;
    let signer = signer_of(signer, timeout)?;
    let authentication = Authentication::PrivateKeyJwt {
        client_id_template,
        signer: Arc::clone(&signer),
        issuer,
    };
    let tokens = TokenClient::new(token_endpoint, audience, authentication, ca, timeout)
        .map(Arc::new)
        .map_err(Error::Client)?;
    Ok((tokens, signer))
}

/// Builds the signer `mode` selects (ADR 0068).
pub(crate) fn signer_of(mode: SignerMode, timeout: Duration) -> Result<Arc<dyn Signer>, Error> {
    match mode {
        SignerMode::File { pem, kid } => FileSigner::new(&pem, kid.as_deref())
            .map(|signer| Arc::new(signer) as Arc<dyn Signer>)
            .map_err(|error| Error::Signer(error.to_string())),
        SignerMode::Transit { settings, ca, key } => {
            let http = oauth_client::http_client(ca.as_ref(), timeout).map_err(Error::Signer)?;
            Ok(Arc::new(TransitSigner::new(
                Transit::new(http, settings),
                key,
            )))
        }
    }
}

/// Builds the job secrets' sealer `mode` selects, none where they are off (ADR 0111).
fn sealer_of(mode: SealerMode, timeout: Duration) -> Result<Option<Arc<dyn SecretSealer>>, Error> {
    match mode {
        SealerMode::None => Ok(None),
        SealerMode::File(path) => FileKeySecretSealer::read(&path)
            .map(|sealer| Some(Arc::new(sealer) as Arc<dyn SecretSealer>))
            .map_err(Error::Sealer),
        SealerMode::Transit { settings, ca, key } => {
            let http = oauth_client::http_client(ca.as_ref(), timeout).map_err(Error::Sealer)?;
            Ok(Some(Arc::new(TransitSecretSealer::new(
                Transit::new(http, settings),
                key,
            ))))
        }
    }
}

/// What a codehub built without its `garam` feature answers a setting that needs garam's
/// adapters (ADR 0106).
#[cfg(not(feature = "garam"))]
const WITHOUT_GARAM: &str = "CODEHUB_AUTHZEN_PROFILE=grn and CODEHUB_DIRECTORY_CHANGES=garam need a \
     codehub built with the garam feature";

/// Builds the garam directory changes over `tokens`.
#[cfg(feature = "garam")]
fn garam_changes(
    url: &str,
    tokens: Arc<TokenClient>,
    ca: Option<&PinnedCa>,
    timeout: Duration,
) -> Result<Arc<dyn DirectoryChanges>, Error> {
    GaramDirectoryChanges::new(url, tokens, ca, timeout)
        .map(|changes| Arc::new(Observed::new("directory", changes)) as Arc<dyn DirectoryChanges>)
        .map_err(Error::DirectoryChanges)
}

/// Refuses the garam directory changes, which this build does not hold (ADR 0106).
#[cfg(not(feature = "garam"))]
fn garam_changes(
    _url: &str,
    _tokens: Arc<TokenClient>,
    _ca: Option<&PinnedCa>,
    _timeout: Duration,
) -> Result<Arc<dyn DirectoryChanges>, Error> {
    Err(Error::IncompatibleSettings(WITHOUT_GARAM))
}

/// Builds the decision point's adapter in garam's `grn` profile (ADR 0043).
#[cfg(feature = "garam")]
fn grn_decider(
    url: &str,
    tokens: Arc<TokenClient>,
    ca: Option<&PinnedCa>,
    timeout: Duration,
    evaluations: bool,
) -> Result<Arc<dyn AuthorisationDecision>, Error> {
    let decider = GrnAuthorisationDecision::new(url, tokens, ca, timeout)
        .map_err(Error::Authorisation)?
        .with_access_evaluations(evaluations);
    Ok(Arc::new(Observed::new("decision_point", decider)))
}

/// Refuses the `grn` profile, which this build does not hold (ADR 0106).
#[cfg(not(feature = "garam"))]
fn grn_decider(
    _url: &str,
    _tokens: Arc<TokenClient>,
    _ca: Option<&PinnedCa>,
    _timeout: Duration,
    _evaluations: bool,
) -> Result<Arc<dyn AuthorisationDecision>, Error> {
    Err(Error::IncompatibleSettings(WITHOUT_GARAM))
}

/// Builds the AuthZEN decision point's adapter and where the directory changes go, and returns
/// the signer of the token client's assertions.
fn authzen(
    mode: AuthzenMode<'_>,
    audience: Option<String>,
    evaluations: bool,
    timeout: Duration,
) -> Result<(Selected, Arc<dyn Signer>), Error> {
    let (tokens, signer) = token_client(
        mode.token_endpoint,
        audience,
        mode.authentication,
        mode.token_ca.as_ref(),
        timeout,
    )?;
    let decider: Arc<dyn AuthorisationDecision> = match mode.profile {
        AuthzenProfile::Plain => Arc::new(Observed::new(
            "decision_point",
            AuthzenAuthorisationDecision::new(
                mode.url,
                Arc::clone(&tokens),
                mode.policy_ca.as_ref(),
                timeout,
            )
            .map_err(Error::Authorisation)?
            .with_access_evaluations(evaluations),
        )),
        AuthzenProfile::Grn => grn_decider(
            mode.url,
            Arc::clone(&tokens),
            mode.policy_ca.as_ref(),
            timeout,
            evaluations,
        )?,
    };
    let changes: Arc<dyn DirectoryChanges> = match mode.garam_url {
        None => Arc::new(()),
        Some(url) => garam_changes(url, tokens, mode.policy_ca.as_ref(), timeout)?,
    };
    Ok(((decider, changes), signer))
}

/// Which routes a serving process answers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Routes {
    /// `/v1` except `/v1/runner/` and `/v1/job/`.
    Api,
    /// `/v1/runner/` and `/v1/job/`.
    RunnerApi,
    /// Every route, after migrating, with the directory outbox relayed in the same process.
    All,
}

/// What a role that serves routes is built from.
struct Http<'a> {
    routes: Routes,
    listen: &'a ListenOptions,
    database: &'a DatabaseOptions,
    /// The read replica serving the immutable reads, if any.
    read_url: Option<&'a str>,
    /// Where migrations are applied, for the role that migrates.
    migration: Option<&'a MigrationOptions>,
    objects: &'a ObjectOptions,
    /// The address clients of the user API reach the object store at, and the keys its grants are
    /// signed with, for a role that serves the user API and was given one (issues #495, #606).
    public_objects: Option<PublicObjects<'a>>,
    landing: &'a LandingOptions,
    /// The owed-checks relay's options, for the role that runs the background work.
    owed_checks: Option<&'a OwedChecksOptions>,
    /// After how long idle a workspace expires, for a role that serves the user API.
    idle_expiry: Option<Duration>,
    /// How long what is deleted is kept.
    retention: Retention,
    overload: &'a OverloadOptions,
    timing: &'a TimingOptions,
    /// How long answering a creation waits for its change, in seconds.
    delivery_wait: u64,
    serving: Serving<'a>,
    telemetry: &'a Telemetry,
    /// How often the backlog is read, in seconds, where this role runs the background work.
    backlog: Option<NonZeroU32>,
    /// The registry token endpoint, for a role that serves the user API.
    registry: Option<&'a RegistryOptions>,
    /// The purge's options, for the role that runs the background work.
    purge: Option<(&'a PurgeOptions, &'a ImageRemovalOptions, &'a SpiffeOptions)>,
    /// The npm registries, for a role that serves the user API.
    npm: Option<&'a NpmOptions>,
    /// The backups' options, for the role that runs the background work.
    backup: Option<&'a BackupOptions>,
    /// The collection's options, for the role that runs the background work.
    collection: Option<&'a CollectionOptions>,
    /// The login module's settings, for `all`, which runs it where they are given (ADR 0108).
    login: Option<&'a LoginOptions>,
    /// The web role's settings with the Transit session it may seal under, for `all`, which runs
    /// it where its public origin is given (ADR 0127).
    web: Option<(&'a WebOptions, &'a signing::TransitOptions)>,
    /// Which SPIFFE IDs each organisation may register a runner by; none for a role that serves
    /// no user API.
    spiffe: SpiffeGrants,
}

/// Connects, and migrates where this is the `all` role, binds and serves until SIGTERM or SIGINT,
/// then finishes the requests in flight and returns.
///
/// # Errors
///
/// An [`Error`] naming the step that failed.
pub async fn run(cli: Cli) -> Result<(), Error> {
    let telemetry =
        Telemetry::install(cli.role.telemetry(), cli.role.name(), cli.role.log_output())?;
    let served = run_role(cli.role, &telemetry).await;
    telemetry.shutdown().await;
    served
}

/// Runs `role` until it stops.
async fn run_role(role: Role, telemetry: &Telemetry) -> Result<(), Error> {
    match role {
        Role::Migrate(options) => {
            migrate(&options.database, &options.migration).await?;
            if options.login.login_issuer.is_some() {
                login_role::migrate(migration_url(&options.database, &options.migration)).await?;
            }
            Ok(())
        }
        Role::Login(options) => {
            let (listen, router) = login_role::server(&options.login).await?;
            // The login role takes no metrics address: it serves `/metrics` where it listens.
            let listen = ListenOptions {
                listen,
                metrics_listen: None,
            };
            listen_and_serve(
                &listen,
                router,
                adapter_http::metrics_router(telemetry.scrape()),
                None,
                None,
                Vec::new(),
                login_role::SHUTDOWN_DEADLINE,
            )
            .await
        }
        Role::LoginInviteAdmin(options) => login_role::invite_admin(&options).await,
        Role::Web(options) => {
            let built = web::server(&options.web, &options.transit)?;
            let listen = ListenOptions {
                listen: built.listen,
                metrics_listen: Some(options.metrics_listen),
            };
            // The probes are served beside `/metrics` on the metrics address alone, since the
            // routes send `/` to the role's listening address (ADR 0127).
            let metrics = adapter_http::metrics_router(telemetry.scrape())
                .merge(adapter_http::health_router(built.readiness));
            listen_and_serve(
                &listen,
                built.router,
                metrics,
                None,
                None,
                vec![built.discovering],
                web::SHUTDOWN_DEADLINE,
            )
            .await
        }
        Role::Worker(options) => work(&options, telemetry).await,
        Role::Bundle(options) => bundle::run(&options).await,
        Role::Bucket(options) => match &options.command {
            BucketCommand::Claim(options) => claim_bucket(options).await,
        },
        Role::Api(options) => {
            serve(Http {
                routes: Routes::Api,
                listen: &options.listen,
                database: &options.database,
                read_url: options.replica.postgres_read_url.as_deref(),
                migration: None,
                objects: &options.objects,
                public_objects: options.public_objects.select()?,
                landing: &options.landing,
                owed_checks: None,
                idle_expiry: options.expiry.idle(),
                retention: Retention::new(options.retention.deletion_retention_seconds),
                overload: &options.overload,
                timing: &options.timing,
                delivery_wait: options.delivery.directory_delivery_wait,
                serving: options.serving(),
                telemetry,
                backlog: None,
                registry: Some(&options.registry),
                purge: None,
                npm: Some(&options.npm),
                backup: None,
                collection: None,
                login: None,
                web: None,
                spiffe: options.runner_registration.runner_spiffe_orgs.clone(),
            })
            .await
        }
        Role::RunnerApi(options) => {
            serve(Http {
                routes: Routes::RunnerApi,
                listen: &options.listen,
                database: &options.database,
                read_url: options.replica.postgres_read_url.as_deref(),
                migration: None,
                objects: &options.objects,
                public_objects: None,
                landing: &options.landing,
                owed_checks: None,
                idle_expiry: None,
                retention: Retention::default(),
                overload: &options.overload,
                timing: &options.timing,
                delivery_wait: UNUSED_DELIVERY_WAIT,
                serving: options.serving(),
                telemetry,
                backlog: None,
                registry: None,
                purge: None,
                npm: None,
                backup: None,
                collection: None,
                login: None,
                web: None,
                spiffe: SpiffeGrants::default(),
            })
            .await
        }
        Role::All(options) => {
            serve(Http {
                routes: Routes::All,
                listen: &options.listen,
                database: &options.database,
                read_url: options.replica.postgres_read_url.as_deref(),
                migration: Some(&options.migration),
                objects: &options.objects,
                public_objects: options.public_objects.select()?,
                landing: &options.landing,
                owed_checks: Some(&options.owed_checks),
                idle_expiry: options.expiry.idle(),
                retention: Retention::new(options.retention.deletion_retention_seconds),
                overload: &options.overload,
                timing: &options.timing,
                delivery_wait: options.delivery.directory_delivery_wait,
                serving: options.serving(),
                telemetry,
                backlog: Some(options.backlog.backlog_interval),
                registry: Some(&options.registry),
                purge: Some((
                    &options.purge,
                    &options.image_removal,
                    &options.runner_mtls.spiffe,
                )),
                npm: Some(&options.npm),
                backup: Some(options.backup.as_ref()),
                collection: Some(&options.collection),
                login: Some(options.login.as_ref()),
                web: Some((options.web.as_ref(), &options.authzen.transit)),
                spiffe: options.runner_registration.runner_spiffe_orgs.clone(),
            })
            .await
        }
    }
}

/// Opens the pool `options` names.
async fn connect(options: &DatabaseOptions) -> Result<Database, Error> {
    postgres::open(options, None).await
}

/// The URL migrations are applied through: the migration URL where one is given.
fn migration_url<'a>(database: &'a DatabaseOptions, migration: &'a MigrationOptions) -> &'a str {
    migration
        .postgres_migrate_url
        .as_deref()
        .unwrap_or(&database.postgres_url)
}

/// Applies the migrations the database has not had.
async fn migrate(options: &DatabaseOptions, migration: &MigrationOptions) -> Result<(), Error> {
    postgres::open_for_migration(options, migration)
        .await?
        .migrate()
        .await
        .map_err(Error::Database)
}

/// Builds the directory outbox's relay, which delivers through `changes`.
fn relay(
    database: &Database,
    changes: Arc<dyn DirectoryChanges>,
    delivery_wait: u64,
) -> Arc<DirectoryRelay<ServerEnvironment>> {
    Arc::new(DirectoryRelay::new(
        Arc::new(PostgresDirectoryOutbox::new(database)),
        changes,
        Arc::new(ServerEnvironment::new("directory relay")),
        Duration::from_secs(delivery_wait),
    ))
}

/// The object store `options` names, with `timeouts` on its calls.
fn object_store(
    options: &ObjectOptions,
    timeouts: &ObjectTimeoutOptions,
) -> Result<S3ObjectStore, Error> {
    S3ObjectStore::new(
        &options.s3_endpoint,
        &options.s3_region,
        &options.s3_bucket,
        &options.s3_access_key,
        &options.s3_secret_key,
        options.max_object_size,
        timeouts.object_timeouts(),
    )
    .map(|store| store.with_expiry(Duration::from_secs(options.grant_expiry_seconds)))
    .map_err(Error::ObjectStore)
}

/// Marks the bucket as this installation's, or takes it over, and says on the standard output how
/// it ended.
async fn claim_bucket(options: &BucketClaimOptions) -> Result<(), Error> {
    let deployment = &options.deployment;
    let database = connect(&deployment.database).await?;
    let ownership = ownership(&database, &deployment.objects, &deployment.timeouts)?;
    let claimed = if options.take_over {
        ownership.take_over().await
    } else {
        ownership.claim().await
    }
    .map_err(Error::NotOwned)?;
    let said = match claimed {
        Claimed::Marked => "the bucket is marked as this installation's",
        Claimed::Already => "the bucket was already marked as this installation's",
        Claimed::TakenOver => {
            "the bucket is taken over: the next repositories are numbered past its mark's"
        }
    };
    println!("{said}");
    Ok(())
}

/// Whether the bucket `options` names is the installation's own, as `database` records it.
pub(crate) fn ownership(
    database: &Database,
    options: &ObjectOptions,
    timeouts: &ObjectTimeoutOptions,
) -> Result<Arc<Ownership>, Error> {
    let marker = S3StoreMarker::new(
        &options.s3_endpoint,
        &options.s3_region,
        &options.s3_bucket,
        &options.s3_access_key,
        &options.s3_secret_key,
        timeouts.object_timeouts(),
    )
    .map_err(Error::StoreMarker)?;
    Ok(Arc::new(Ownership {
        installation: Arc::new(PostgresInstallation::new(database)),
        marker: Arc::new(marker),
    }))
}

/// The store of the npm registries' tarballs, beside the objects in the bucket `options` names.
fn package_tarballs(
    options: &ObjectOptions,
    timeouts: &ObjectTimeoutOptions,
) -> Result<S3PackageTarballs, Error> {
    S3PackageTarballs::new(
        &options.s3_endpoint,
        &options.s3_region,
        &options.s3_bucket,
        &options.s3_access_key,
        &options.s3_secret_key,
        timeouts.object_timeouts(),
    )
    .map_err(Error::PackageTarballs)
}

/// Builds the follower that plans the checks of what arrives on `main`, and says where `owed`
/// names a setting nothing uses any more.
fn check_follower(
    adapters: PostLandChecksAdapters,
    marks: Arc<dyn CollectionMarks>,
    attempts: LandingAttempts,
    owed: &OwedChecksOptions,
) -> CheckFollower<ServerEnvironment> {
    if owed.owed_checks_grace_seconds.is_some() {
        tracing::warn!(
            "--owed-checks-grace-seconds (CODEHUB_OWED_CHECKS_GRACE_SECONDS) is not used: the \
             checks follow main by position and wait for no landing to queue them; the next \
             version refuses it"
        );
    }
    assembly::check_follower(
        adapters,
        marks,
        attempts,
        Arc::new(ServerEnvironment::new("check follower")),
    )
}

/// A task a process runs beside its server until the server stops.
type Background = Pin<Box<dyn Future<Output = ()> + Send>>;

/// The directory outbox's relay, as a background task.
fn delivering(relay: Arc<DirectoryRelay<ServerEnvironment>>) -> Background {
    Box::pin(async move { relay.run().await })
}

/// The sweep that expires the workspaces idle for `idle`, as a background task.
fn expiring(database: &Database, idle: Duration) -> Background {
    let expiry = WorkspaceExpiry::new(
        ExpiryAdapters {
            drafts: Arc::new(PostgresDraftStore::new(database)),
            queue: Arc::new(PostgresJobQueue::new(database)),
            cache_refs: Arc::new(PostgresCacheRefs::new(database)),
        },
        Arc::new(ServerEnvironment::new("workspace expiry")),
        idle,
    );
    Box::pin(async move { expiry.run().await })
}

/// The check follower, and what states the conclusions of the checks it queued, as one background
/// task.
fn following(follower: CheckFollower<ServerEnvironment>, database: &Database) -> Background {
    let statements = CheckStatements::new(
        Arc::new(PostgresCheckPlanning::new(database)),
        Arc::new(PostgresLedger::new(database)),
        Arc::new(PostgresLedger::new(database)),
        Arc::new(ServerEnvironment::new("check statements")),
    );
    Box::pin(async move {
        tokio::join!(follower.run(), statements.run());
    })
}

/// The stores a purge removes from, beside the rows.
struct Purged {
    objects: Arc<dyn ObjectStore>,
    incoming: Arc<dyn IncomingUploads>,
    tarballs: Arc<dyn PackageTarballs>,
    images: Option<Arc<dyn RepositoryImages>>,
}

/// The purge of what is past its retention, as a background task. A repository's second look waits
/// on grants lasting `grant_expiry`.
fn purging(
    database: &Database,
    stores: Purged,
    ownership: Arc<Ownership>,
    retention: Retention,
    grant_expiry: Duration,
    purge: &PurgeOptions,
) -> Background {
    let purger = Purger {
        directory: Arc::new(PostgresDirectoryPurge::new(database)),
        objects: stores.objects,
        incoming: stores.incoming,
        ownership,
        tarballs: stores.tarballs,
        images: stores.images,
        retention,
        abandoned_import: purge.abandoned_import(),
        grant_expiry,
        environment: Arc::new(ServerEnvironment::new("purge")),
    };
    Box::pin(async move { purger.run().await })
}

/// The sweep of abandoned uploads and of holds without a holder (ADR 0113), as a background task.
fn sweeping_uploads(database: &Database, incoming: Arc<dyn IncomingUploads>) -> Background {
    let sweep = UploadSweep {
        ports: SweepPorts {
            incoming,
            holds: Arc::new(PostgresContentHolds::new(database)),
            drafts: Arc::new(PostgresDraftStore::new(database)),
            queue: Arc::new(PostgresJobQueue::new(database)),
        },
        environment: Arc::new(ServerEnvironment::new("upload sweep")),
    };
    Box::pin(async move { sweep.run().await })
}

/// The naming of files above 8 MiB that holders registered (ADR 0113 "Large files"), one at a
/// time, as a background task.
fn naming_large_files(
    database: &Database,
    objects: Arc<dyn ObjectStore>,
    incoming: Arc<dyn IncomingUploads>,
) -> Background {
    let naming = LargeFileNaming {
        ports: UploadPorts {
            incoming,
            objects,
            marks: Arc::new(PostgresCollectionMarks::new(database)),
            holds: Arc::new(PostgresContentHolds::new(database)),
        },
        environment: Arc::new(ServerEnvironment::new("large file naming")),
    };
    Box::pin(async move { naming.run().await })
}

/// The scheduled backups, as a background task.
fn backing_up(backups: Backups<ServerEnvironment>) -> Background {
    Box::pin(async move { backups.run().await })
}

/// The collection of the objects nothing references (ADR 0083), as a background task.
/// How long the mark made as the installation starts waits before asking a store that did not
/// answer again.
const MARK_RETRY: Duration = Duration::from_secs(30);

/// Marks the bucket where it holds nothing at all, as the installation starts, so that the objects
/// written before the purge's or the collection's first check are in a store already marked
/// (issue #468). A store that does not answer is asked again, without holding the start back.
fn marking(ownership: Arc<Ownership>) -> Background {
    Box::pin(async move {
        loop {
            match ownership.mark_if_empty().await {
                Ok(true) => {
                    tracing::info!("the bucket held nothing, and is marked as this installation's");
                    return;
                }
                Ok(false) => return,
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "the bucket could not be marked as this installation starts; asking again"
                    );
                    tokio::time::sleep(MARK_RETRY).await;
                }
            }
        }
    })
}

fn collecting(
    database: &Database,
    objects: Arc<dyn ObjectStore>,
    ownership: Arc<Ownership>,
    options: &CollectionOptions,
) -> Background {
    let collections = Collections {
        schedule: Arc::new(PostgresBackupSchedule::collections(database)),
        ports: CollectionPorts {
            objects,
            marks: Arc::new(PostgresCollectionMarks::new(database)),
            holds: Arc::new(PostgresContentHolds::new(database)),
            log: Arc::new(PostgresChangesetLog::new(database)),
            drafts: Arc::new(PostgresDraftStore::new(database)),
            cache_refs: Arc::new(PostgresCacheRefs::new(database)),
            queue: Arc::new(PostgresJobQueue::new(database)),
        },
        settings: options.settings(),
        ownership,
        environment: Arc::new(ServerEnvironment::new("collection")),
    };
    Box::pin(async move { collections.run().await })
}

/// Delivers the directory outbox, queues owed checks, expires idle workspaces, purges what is
/// past its retention, backs the repositories up where a destination is given, and answers the
/// probes on the listening address.
async fn work(options: &WorkerOptions, telemetry: &Telemetry) -> Result<(), Error> {
    let delivery = select_delivery(&options.authzen, &options.directory)?;
    let timeouts = options.object_timeouts.object_timeouts();
    let removal = options
        .image_removal
        .configure(
            &options.registry,
            Signing {
                transit: &options.authzen.transit,
                timeout: options.timing.authzen_timeout(),
            },
            &options.objects,
            &options.spiffe,
            timeouts.connect,
            timeouts.read,
        )
        .map_err(Error::Registry)?;
    let (images, svid) =
        removal.map_or((None, None), |removal| (Some(removal.images), removal.svid));
    let database = connect(&options.database).await?;
    let changes: Arc<dyn DirectoryChanges> = match delivery {
        None => Arc::new(()),
        Some(delivery) => {
            let (tokens, _) = token_client(
                delivery.token_endpoint,
                options.authzen.authzen_audience.clone(),
                delivery.authentication,
                delivery.token_ca.as_ref(),
                options.timing.authzen_timeout(),
            )?;
            garam_changes(
                delivery.url,
                tokens,
                delivery.policy_ca.as_ref(),
                options.timing.authzen_timeout(),
            )?
        }
    };
    let directory = relay(&database, changes, UNUSED_DELIVERY_WAIT);
    // As in a serving role, the probe asks the store itself and the work asks the observed one.
    let probed = Arc::new(object_store(&options.objects, &options.object_timeouts)?);
    let objects = Arc::new(Observed::new(
        "object_store",
        object_store(&options.objects, &options.object_timeouts)?,
    ));
    let checks_follower = check_follower(
        PostLandChecksAdapters {
            objects: objects.clone(),
            holds: Arc::new(PostgresContentHolds::new(&database)),
            derived: Arc::new(PostgresDerivedData::new(&database)),
            commits: Arc::new(PostgresCommits::new(&database)),
            landings: Arc::new(PostgresLedger::new(&database)),
            log: Arc::new(PostgresChangesetLog::new(&database)),
            directory: Arc::new(PostgresRepositoryDirectory::new(&database)),
            queue: Arc::new(PostgresJobQueue::new(&database)),
            planning: Arc::new(PostgresCheckPlanning::new(&database)),
            definitions: Arc::new(TomlCheckDefinitions::new().map_err(Error::Definitions)?),
            owed: Arc::new(PostgresOwedChecks::new(&database)),
            positions: Arc::new(PostgresCheckPositions::new(&database)),
        },
        Arc::new(PostgresCollectionMarks::new(&database)),
        LandingAttempts::new(options.landing.landing_attempts),
        &options.owed_checks,
    );
    let _watching = Telemetry::watch(
        database.clone(),
        Some((
            Arc::new(PostgresBacklog::new(&database)) as Arc<dyn Backlog>,
            Duration::from_secs(u64::from(options.backlog.backlog_interval.get())),
        )),
    );
    if images.is_none() {
        tracing::warn!(
            "no image registry is configured, so the purge removes no images: where a registry \
             does take codehub's tokens, a repository created under a purged one's name sees the \
             old images; give this role the registry settings of the api"
        );
    }
    let mut background = vec![delivering(directory), following(checks_follower, &database)];
    background.extend(svid.map(mtls::reloading));
    background.extend(
        bundle::backups(
            &database,
            objects.clone(),
            &options.backup,
            &options.objects,
            &options.object_timeouts,
        )?
        .map(backing_up),
    );
    let ownership = ownership(&database, &options.objects, &options.object_timeouts)?;
    background.push(marking(Arc::clone(&ownership)));
    if options.collection.collection_enabled {
        background.push(collecting(
            &database,
            objects.clone(),
            Arc::clone(&ownership),
            &options.collection,
        ));
    }
    let incoming: Arc<dyn IncomingUploads> =
        Arc::new(object_store(&options.objects, &options.object_timeouts)?);
    background.push(sweeping_uploads(&database, Arc::clone(&incoming)));
    background.push(naming_large_files(
        &database,
        objects.clone(),
        Arc::clone(&incoming),
    ));
    background.push(purging(
        &database,
        Purged {
            objects,
            incoming,
            tarballs: Arc::new(package_tarballs(
                &options.objects,
                &options.object_timeouts,
            )?),
            images,
        },
        ownership,
        Retention::new(options.retention.deletion_retention_seconds),
        Duration::from_secs(options.objects.grant_expiry_seconds),
        &options.purge,
    ));
    background.extend(options.expiry.idle().map(|idle| expiring(&database, idle)));
    let readiness = Probe {
        directory: Arc::new(PostgresRepositoryDirectory::new(&database)),
        schema: Arc::new(database),
        objects: Some(probed),
    };
    listen_and_serve(
        &options.listen,
        adapter_http::health_router(Arc::new(readiness)),
        adapter_http::metrics_router(telemetry.scrape()),
        None,
        None,
        background,
        options.timing.shutdown_deadline(),
    )
    .await
}

/// Builds the adapters and use cases a role that serves routes needs and serves them.
async fn serve(http: Http<'_>) -> Result<(), Error> {
    let Http {
        routes,
        listen,
        database: database_options,
        read_url,
        migration,
        objects: object_options,
        public_objects,
        landing,
        idle_expiry,
        owed_checks,
        retention,
        overload,
        timing,
        delivery_wait,
        serving,
        telemetry,
        backlog,
        registry,
        purge,
        npm,
        backup,
        collection,
        login,
        web,
        spiffe,
    } = http;
    let npm = npm
        .map(NpmOptions::configure)
        .transpose()
        .map_err(Error::Npm)?
        .flatten();
    let signing = Signing {
        transit: &serving.client.transit,
        timeout: timing.authzen_timeout(),
    };
    let purge = purge
        .zip(registry)
        .map(|((purge, removal, spiffe), tokens)| {
            let timeouts = overload.objects.object_timeouts();
            removal
                .configure(
                    tokens,
                    signing,
                    object_options,
                    spiffe,
                    timeouts.connect,
                    timeouts.read,
                )
                .map(|removal| (purge, removal))
        })
        .transpose()
        .map_err(Error::Registry)?;
    let registry = registry
        .map(|registry| registry.configure(signing))
        .transpose()
        .map_err(Error::Registry)?
        .flatten();
    let selection = serving.select()?;
    let administration = selection.administration;
    let sealer = sealer_of(selection.sealer, timing.authzen_timeout())?;
    let job_tokens = selection
        .job_tokens
        .map(|mode| {
            signer_of(mode.signer, timing.authzen_timeout())
                .map_err(|error| Error::JobTokens(error.to_string()))
                .map(|signer| JobKeys {
                    issuer: mode.issuer,
                    signer,
                })
                .map(|keys| (keys, mode.audience, mode.lifetime))
        })
        .transpose()?;
    let identity = verifier(
        selection.identity,
        Duration::from_secs(serving.identity.jwks_min_refetch_seconds),
        overload.identity_timeout(),
    )?;
    let login = login.filter(|options| options.is_set());
    if let Some(migration) = migration {
        migrate(database_options, migration).await?;
        if login.is_some() {
            login_role::migrate(migration_url(database_options, migration)).await?;
        }
    }
    let login = match login {
        Some(options) => Some(login_role::server(options).await?),
        None => None,
    };
    let web = web
        .filter(|(options, _)| options.is_set())
        .map(|(options, transit)| web::server(options, transit))
        .transpose()?;
    let database = postgres::open(database_options, read_url).await?;
    let _watching = Telemetry::watch(
        database.clone(),
        backlog.map(|interval| {
            (
                Arc::new(PostgresBacklog::new(&database)) as Arc<dyn Backlog>,
                Duration::from_secs(u64::from(interval.get())),
            )
        }),
    );
    let rate_allowance = Arc::new(PostgresRateAllowance::new(&database));
    let ((authorisation, changes), signer): (Selected, Option<Arc<dyn Signer>>) =
        match selection.authorisation {
            AuthorisationMode::Postgres => (
                (
                    Arc::new(Observed::new(
                        "decision_point",
                        PostgresAuthorisationDecision::new(&database),
                    )),
                    Arc::new(()),
                ),
                None,
            ),
            AuthorisationMode::Authzen(mode) => {
                let (selected, signer) = authzen(
                    *mode,
                    serving.client.authzen_audience.clone(),
                    serving.authorisation.authzen_evaluations,
                    timing.authzen_timeout(),
                )?;
                (selected, Some(signer))
            }
        };
    let relay = relay(&database, Arc::clone(&changes), delivery_wait);
    // The grants the user API answers are signed for the address its clients reach the store at,
    // where it has one, with the keys given for it; the job API's and the server's own requests
    // stay at the endpoint, with the store's own keys.
    let store = || {
        let store = object_store(object_options, &overload.objects)?;
        let Some(public) = public_objects else {
            return Ok(store);
        };
        let store = store
            .with_public_endpoint(public.endpoint)
            .map_err(Error::ObjectStore)?;
        match public.keys {
            Some(keys) => store
                .with_public_credentials(keys.access_key, keys.secret_key)
                .map_err(Error::ObjectStore),
            None => Ok(store),
        }
    };
    // The readiness probe asks the store itself, not the observed one: a probe every few seconds
    // would be a trace of its own and skew the store's latency.
    let probed = Arc::new(store()?);
    let objects = Arc::new(Observed::new("object_store", store()?));
    let runner = serving.runner.unwrap_or(&UNUSED_RUNNER);
    let runner_mtls = serving.runner_mtls;
    // Built here, before the readiness probe takes the database; only `all` runs it.
    let expiry = idle_expiry.map(|idle| expiring(&database, idle));
    let tarballs: Arc<dyn PackageTarballs> =
        Arc::new(package_tarballs(object_options, &overload.objects)?);
    let ownership = ownership(&database, object_options, &overload.objects)?;
    let incoming: Arc<dyn IncomingUploads> = Arc::new(store()?);
    let uploads = purge
        .as_ref()
        .map(|_| sweeping_uploads(&database, Arc::clone(&incoming)));
    let naming = purge
        .as_ref()
        .map(|_| naming_large_files(&database, objects.clone(), Arc::clone(&incoming)));
    let (purge, purge_svid) = purge.map_or((None, None), |(options, removal)| {
        let (images, svid) =
            removal.map_or((None, None), |removal| (Some(removal.images), removal.svid));
        let purge = purging(
            &database,
            Purged {
                objects: objects.clone(),
                incoming: Arc::clone(&incoming),
                tarballs: Arc::clone(&tarballs),
                images,
            },
            Arc::clone(&ownership),
            retention,
            Duration::from_secs(object_options.grant_expiry_seconds),
            options,
        );
        (Some(purge), svid)
    });
    let backups = match backup {
        Some(backup) => bundle::backups(
            &database,
            objects.clone(),
            backup,
            object_options,
            &overload.objects,
        )?,
        None => None,
    }
    .map(backing_up);
    let marked = marking(Arc::clone(&ownership));
    let collection = collection
        .filter(|options| options.collection_enabled)
        .map(|options| collecting(&database, objects.clone(), ownership, options));
    let npm = npm.map(|npm| {
        Arc::new(NpmRegistry {
            packages: Arc::new(PackagesService::new(
                PackagesAdapters {
                    directory: Arc::new(PostgresRepositoryDirectory::new(&database)),
                    authorisation: Arc::clone(&authorisation),
                    index: Arc::new(PostgresPackageIndex::new(&database)),
                    tarballs: Arc::clone(&tarballs),
                },
                npm.origin,
                unix_now,
            )),
            public_url: npm.public_url,
            publish_limit: npm.publish_limit,
            publishing: Publishing::new(npm.publish_concurrency),
        })
    });
    let assembly = Assembly {
        objects: objects.clone(),
        incoming: Arc::clone(&incoming),
        holds: Arc::new(PostgresContentHolds::new(&database)),
        log: Arc::new(PostgresChangesetLog::new(&database)),
        owed: Arc::new(PostgresOwedChecks::new(&database)),
        positions: Arc::new(PostgresCheckPositions::new(&database)),
        derived: Arc::new(PostgresDerivedData::new(&database)),
        commits: Arc::new(PostgresCommits::new(&database)),
        landings: Arc::new(PostgresLedger::new(&database)),
        drafts: Arc::new(PostgresDraftStore::new(&database)),
        directory: Arc::new(PostgresRepositoryDirectory::new(&database)),
        authorisation,
        membership: Arc::new(PostgresMembership::new(&database)),
        queue: Arc::new(PostgresJobQueue::new(&database)),
        planning: Arc::new(PostgresCheckPlanning::new(&database)),
        cache_refs: Arc::new(PostgresCacheRefs::new(&database)),
        releases: Arc::new(PostgresReleaseRefs::new(&database)),
        registry: Arc::new(PostgresRunnerRegistry::new(&database)),
        definitions: Arc::new(TomlCheckDefinitions::new().map_err(Error::Definitions)?),
        changes,
        delivery: relay.clone(),
        identity,
        principals: Arc::new(PostgresPrincipalDirectory::new(&database)),
        marks: Arc::new(PostgresCollectionMarks::new(&database)),
        administration,
        retention,
        max_upload_size: object_options.max_object_size,
        max_file_size: object_options.max_file_size,
        attempts: LandingAttempts::new(landing.landing_attempts),
        outside_limit: serving.authorisation.answer_limit(),
        pause: |time| Box::pin(tokio::time::sleep(time)),
        lease: i64::from(runner.runner_lease.get()),
        idle_expiry,
        spiffe,
    };
    let follower = owed_checks.map(|owed| {
        let follower = check_follower(
            assembly.post_land_checks_adapters(),
            Arc::clone(&assembly.marks),
            assembly.attempts,
            owed,
        );
        following(follower, &database)
    });
    // The URL npm's registries are served at is the one clients reach the server at, which a DPoP
    // proof names (ADR 0102).
    let public_url = npm.as_ref().map(|registry| registry.public_url.clone());
    let registry_signer = registry
        .as_ref()
        .map(|registry| Arc::clone(&registry.signer));
    let vault = JobSecretVault {
        store: Arc::new(PostgresJobSecrets::new(&database)),
        sealer,
    };
    let state = ApiState {
        authentication: Arc::new(assembly.authentication()),
        repositories: Arc::new(assembly.repositories()),
        repository_list: Arc::new(assembly.repository_list()),
        members: Arc::new(assembly.members()),
        source_control: Arc::new(assembly.source_control()),
        runners: Arc::new(assembly.runners()),
        jobs: Arc::new(assembly.jobs()),
        job_api: Arc::new(match &job_tokens {
            Some((keys, audience, lifetime)) => assembly
                .jobs()
                .with_secrets(vault.clone())
                .with_identity_tokens(IdentityTokens {
                    issuance: Arc::new(JwtIdentityTokenIssuance::new(
                        Arc::clone(&keys.signer),
                        keys.issuer.clone(),
                    )),
                    audience: audience.clone(),
                    lifetime: *lifetime,
                }),
            None => assembly.jobs().with_secrets(vault.clone()),
        }),
        checks: Arc::new(assembly.checks()),
        runs: Arc::new(assembly.runs()),
        secrets: Arc::new(assembly.secrets(vault)),
        registry_token: registry.map(|registry| {
            Arc::new(assembly.registry_token(registry.issuance, registry.service, unix_now))
                as Arc<dyn RegistryToken>
        }),
        settings: RunnerSettings {
            hold: Duration::from_secs(runner.runner_claim_hold),
            retry_interval: CLAIM_RETRY_INTERVAL,
            heartbeat_interval: Duration::from_secs(u64::from(
                runner.runner_heartbeat_interval.get(),
            )),
            pause,
            bearer: !runner_mtls.is_some_and(|mtls| mtls.runner_mtls_only),
        },
        readiness: Arc::new(Probe {
            directory: Arc::new(PostgresRepositoryDirectory::new(&database)),
            schema: Arc::new(database),
            objects: Some(probed),
        }),
        limits: overload.limits(rate_allowance, object_options.max_file_size),
        npm,
        public_url,
    };
    let mtls = match runner_mtls {
        Some(options) => mtls::bind(options).await?,
        None => None,
    };
    let (router, runner_mtls, mut background) = match (routes, mtls.is_some()) {
        (Routes::Api, _) => (adapter_http::api_router(state), None, vec![marked]),
        (Routes::RunnerApi, false) => (adapter_http::runner_router(state), None, Vec::new()),
        (Routes::RunnerApi, true) => {
            let routers = adapter_http::runner_router_with_runner_mtls(state);
            (routers.router, Some(routers.runner_mtls), Vec::new())
        }
        (Routes::All, with_mtls) => {
            let mut background = vec![marked, delivering(relay)];
            background.extend(follower);
            background.extend(expiry);
            background.extend(uploads);
            background.extend(naming);
            background.extend(purge);
            background.extend(purge_svid.map(mtls::reloading));
            background.extend(backups);
            background.extend(collection);
            if with_mtls {
                let routers = adapter_http::router_with_runner_mtls(state);
                (routers.router, Some(routers.runner_mtls), background)
            } else {
                (adapter_http::router(state), None, background)
            }
        }
    };
    let runner_mtls = match (mtls, runner_mtls) {
        (Some(mtls), Some(router)) => {
            background.push(mtls.reloading);
            Some(Served {
                listen: mtls.listen,
                listener: mtls.listener,
                router: router.layer(axum::middleware::from_fn(mtls::workload)),
            })
        }
        _ => None,
    };
    // The roles that serve the user API publish the keys garam verifies the AuthZEN client's
    // assertions with (ADR 0068).
    let router = match signer {
        Some(signer) if routes != Routes::RunnerApi => {
            router.merge(adapter_http::jwks_router(signer))
        }
        _ => router,
    };
    // And the keys the image registry verifies the registry's tokens with.
    let router = match registry_signer {
        Some(signer) if routes != Routes::RunnerApi => {
            router.merge(adapter_http::registry_jwks_router(signer))
        }
        _ => router,
    };
    // They publish the job identity token's keys and discovery document too, where a key signs
    // them (ADR 0122).
    let router = match job_tokens {
        Some((keys, _, _)) if routes != Routes::RunnerApi => {
            router.merge(adapter_http::job_keys_router(keys))
        }
        _ => router,
    };
    if let Some(built) = web {
        background.push(serving_beside("web role", built.listen, built.router).await?);
        background.push(built.discovering);
    }
    listen_and_serve(
        listen,
        router,
        adapter_http::metrics_router(telemetry.scrape()),
        runner_mtls,
        login,
        background,
        timing.shutdown_deadline(),
    )
    .await
}

/// Binds `listen` and serves `router` there, the router of the `what`, as a background task of
/// `all`, which stops with the process.
async fn serving_beside(
    what: &'static str,
    listen: SocketAddr,
    router: axum::Router,
) -> Result<Background, Error> {
    let listener = TcpListener::bind(listen)
        .await
        .map_err(|error| Error::Bind(listen, error))?;
    let address = listener.local_addr().map_err(Error::Serve)?;
    // Nowhere left to report a failed stderr write.
    let _ = writeln!(std::io::stderr(), "codehub {what} listening on {address}");
    Ok(Box::pin(async move {
        if let Err(error) = axum::serve(listener, router).await {
            tracing::error!(%error, "the {what} stopped serving");
        }
    }))
}

/// The runner API's mTLS listener, bound, and what it serves.
struct Served {
    listen: SocketAddr,
    listener: mtls::MtlsListener,
    router: axum::Router,
}

/// Binds the listening address and serves `router`, `metrics` beside it or on the metrics address
/// where one is given, the runner API on its mTLS listener where it has one, and the login
/// module's router on its own address where `all` runs it, with the `background` tasks running
/// alongside, until SIGTERM or SIGINT; then lets the requests in flight on every listener finish
/// for up to `deadline` and returns, dropping any still open.
async fn listen_and_serve(
    listen: &ListenOptions,
    router: axum::Router,
    metrics: axum::Router,
    runner_mtls: Option<Served>,
    login: Option<(SocketAddr, axum::Router)>,
    background: Vec<Background>,
    deadline: Duration,
) -> Result<(), Error> {
    let bind = |address: SocketAddr| async move {
        TcpListener::bind(address)
            .await
            .map_err(|error| Error::Bind(address, error))
    };
    let listener = bind(listen.listen).await?;
    let address = listener.local_addr().map_err(Error::Serve)?;
    let (router, metrics) = match listen.metrics_listen {
        Some(address) => (router, Some((bind(address).await?, metrics))),
        None => (router.merge(metrics), None),
    };
    let mut terminate = signal(SignalKind::terminate()).map_err(Error::Serve)?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(Error::Serve)?;
    // Nowhere left to report a failed stderr write.
    let _ = writeln!(std::io::stderr(), "codehub listening on {address}");
    if let Some(served) = &runner_mtls {
        let _ = writeln!(
            std::io::stderr(),
            "codehub serving the runner API over SPIFFE mTLS on {}",
            served.listen
        );
    }
    if let Some((listener, _)) = &metrics {
        let address = listener.local_addr().map_err(Error::Serve)?;
        let _ = writeln!(std::io::stderr(), "codehub serving /metrics on {address}");
    }
    let login = match login {
        Some((address, router)) => {
            let listener = bind(address).await?;
            let address = listener.local_addr().map_err(Error::Serve)?;
            let _ = writeln!(
                std::io::stderr(),
                "codehub login module listening on {address}"
            );
            Some((listener, router))
        }
        None => None,
    };
    let (stop, stopping) = tokio::sync::watch::channel(false);
    let stopped = move || {
        let mut stopping = stopping.clone();
        async move {
            // Ends with `true` sent, or with the sender gone, either of which is a stop.
            let _ = stopping.wait_for(|stopped| *stopped).await;
        }
    };
    let background: Vec<_> = background.into_iter().map(tokio::spawn).collect();
    let signalled = tokio::spawn(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        let _ = stop.send(true);
    });
    let http = serve_until(listener, router, stopped(), deadline);
    let mtls = async {
        match runner_mtls {
            Some(served) => serve_until(served.listener, served.router, stopped(), deadline).await,
            None => Ok(()),
        }
    };
    let metrics = async {
        match metrics {
            Some((listener, router)) => serve_until(listener, router, stopped(), deadline).await,
            None => Ok(()),
        }
    };
    let login = async {
        match login {
            Some((listener, router)) => serve_until(listener, router, stopped(), deadline).await,
            None => Ok(()),
        }
    };
    let (http, mtls, metrics, login) = tokio::join!(http, mtls, metrics, login);
    let served = http.and(mtls).and(metrics).and(login).map_err(Error::Serve);
    signalled.abort();
    for task in background {
        task.abort();
    }
    served
}

/// The longest a stopping server goes on accepting connections while it answers `/readyz` with
/// 503, so that a load balancer probing it takes it out of rotation before it stops accepting.
const DRAIN_NOTICE: Duration = Duration::from_secs(5);

/// Serves `router` on `listener` until `stop` completes; from then, for the fifth of `deadline`
/// but at most [`DRAIN_NOTICE`], answers `/readyz` with 503 and serves on, then stops accepting,
/// waits for the requests in flight and returns at `deadline` from `stop` at the latest, leaving
/// any still open to be dropped with the runtime (ADR 0055).
async fn serve_until<L>(
    listener: L,
    router: axum::Router,
    stop: impl Future<Output = ()> + Send + 'static,
    deadline: Duration,
) -> std::io::Result<()>
where
    L: axum::serve::Listener,
    L::Addr: for<'a> axum::extract::connect_info::Connected<axum::serve::IncomingStream<'a, L>>
        + Clone
        + std::fmt::Debug
        + Send
        + Sync
        + 'static,
{
    let (stopped, stopping) = tokio::sync::oneshot::channel();
    let draining = Arc::new(AtomicBool::new(false));
    let router = router.layer(axum::middleware::from_fn_with_state(
        Arc::clone(&draining),
        not_ready_while_draining,
    ));
    let serving = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<L::Addr>(),
    )
    .with_graceful_shutdown(async move {
        stop.await;
        draining.store(true, Ordering::Release);
        // The receiver outlives the server, which is waiting for this.
        let _ = stopped.send(());
        tokio::time::sleep((deadline / 5).min(DRAIN_NOTICE)).await;
    })
    .into_future();
    tokio::pin!(serving);
    tokio::select! {
        served = &mut serving => served,
        Ok(()) = stopping => {
            tokio::select! {
                served = &mut serving => served,
                () = tokio::time::sleep(deadline) => Ok(()),
            }
        }
    }
}

/// Answers `/readyz` with 503 once `draining`, so that a load balancer probing a process that is
/// stopping stops sending requests to it.
async fn not_ready_while_draining(
    axum::extract::State(draining): axum::extract::State<Arc<AtomicBool>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if request.uri().path() == "/readyz" && draining.load(Ordering::Acquire) {
        return (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "the server is shutting down",
        )
            .into_response();
    }
    next.run(request).await
}

#[cfg(test)]
mod tests;
