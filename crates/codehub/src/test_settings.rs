//! The settings the tests of more than one settings module start from.

use std::ffi::OsString;
use std::net::SocketAddr;
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::PathBuf;
use std::sync::OnceLock;

use app::use_case::ledger::landing_attempts::LandingAttempts;

use crate::access::{
    Authorisation, AuthorisationOptions, AuthzenClientAuthentication, AuthzenClientOptions,
    AuthzenProfile, Identity, IdentityOptions,
};
use crate::bundle::{BackupOptions, BundleDestinationOptions};
use crate::checks::{
    JobTokenOptions, OwedChecksOptions, RunnerOptions, RunnerRegistrationOptions, SealerKind,
    SecretsOptions,
};
use crate::ledger::LandingOptions;
use crate::listen::ListenOptions;
use crate::login_role::LoginOptions;
use crate::organisation::{
    DeliveryOptions, DirectoryChangesMode, DirectoryOptions, PurgeOptions, RetentionOptions,
};
use crate::overload::{ObjectTimeoutOptions, OverloadOptions, RateScope, TimingOptions};
use crate::postgres::{DatabaseOptions, MigrationOptions, PostgresSettings, ReplicaOptions};
use crate::settings::{AllOptions, Cli, Role};
use crate::signing::{SERVICE_ACCOUNT_TOKEN, SignerKind, TransitOptions};
use crate::store::{CollectionOptions, ObjectOptions, PublicObjectOptions};
use crate::telemetry::{BacklogOptions, TelemetryOptions};
use crate::web::WebOptions;
use crate::workspaces::ExpiryOptions;
use crate::{ImageRemovalOptions, NpmOptions, RegistryOptions};

pub(crate) fn config(postgres_url: &str) -> AllOptions {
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
            owed_checks_grace_seconds: Some(1),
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
pub(crate) fn parse(args: &[&str]) -> AllOptions {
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

/// The command line of `words`, after the program's name.
pub(crate) fn command_line(words: &[&str]) -> Vec<OsString> {
    ["codehub"]
        .iter()
        .chain(words)
        .map(OsString::from)
        .collect()
}

/// The words of an `api` command line that parses, followed by `extra`.
pub(crate) fn api_line(extra: &[&str]) -> Vec<OsString> {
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
pub(crate) fn refused_in(line: Vec<OsString>, set: Option<&str>) -> String {
    Cli::try_from_args_in(line, |variable| Some(variable) == set)
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default()
}

/// A change to the settings of a case.
pub(crate) type Change = fn(&mut AllOptions);

/// The message `select` refuses `config` with after `change`, none where it selects.
pub(crate) fn refusal(change: impl FnOnce(&mut AllOptions)) -> Option<String> {
    let mut config = config("postgres://db.example/codehub");
    change(&mut config);
    config
        .serving()
        .select()
        .err()
        .map(|error| error.to_string())
}

/// Settings of the `grn` profile, delivering to garam.
pub(crate) fn grn(config: &mut AllOptions) {
    config.authzen.authzen_profile = AuthzenProfile::Grn;
    config.authzen.authzen_key_file = Some(key_file());
    config.directory.directory_changes = DirectoryChangesMode::Garam;
}

/// Settings of the `grn` profile whose assertions a Transit key signs.
pub(crate) fn transit(config: &mut AllOptions) {
    grn(config);
    config.authzen.authzen_key_file = None;
    config.authzen.authzen_key_id = None;
    config.authzen.authzen_signer = SignerKind::Transit;
    config.authzen.authzen_transit_key = Some("codehub-authzen".to_owned());
    config.authzen.transit.transit_addr = Some("https://openbao.openbao:8200".to_owned());
    config.authzen.transit.transit_role = Some("codehub-transit".to_owned());
}

/// A readable file in the temporary directory, written once so that parallel tests read it
/// whole.
pub(crate) fn key_file() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        let path = std::env::temp_dir().join(format!("codehub-key-{}.pem", std::process::id()));
        std::fs::write(&path, "key-bytes").unwrap();
        path
    })
    .clone()
}

/// A file in the temporary directory named for this test, holding `contents`.
pub(crate) fn written(name: &str, contents: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("codehub-{name}-{}", std::process::id()));
    std::fs::write(&path, contents).unwrap();
    path
}
