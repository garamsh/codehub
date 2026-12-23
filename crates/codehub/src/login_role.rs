//! The login module's composition (ADR 0108): its settings, the `login` role, which serves the
//! OpenID Connect provider on its own listening address and database connection, and the
//! migrations of schema `login`, which `migrate` and `all` apply where the login module is
//! configured.

use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use adapter_http::Scrape;
use clap::Args;
use jwt_signer::{FileSigner, Signer};
use login::domain::provider::client::{Client, ClientId, Clients};
use login::domain::provider::issuer::{Audience, Issuer};
use login::use_case::provider::{IntrospectionClient, Lifetimes, Provider, ProviderSettings};
use login_adapter_http::{DEVICE_VERIFICATION_PATH, LoginRoutes, NotReady, Readiness};
use login_adapter_jwt::JwtAccessTokenSigning;
use login_adapter_postgres::{
    LoginDatabase, LoginDatabaseError, LoginDatabaseOptions, PostgresGrantStore,
};
use tokio::time::timeout;

use crate::telemetry::TelemetryOptions;
use crate::{Error, unix_now};

/// The public client `ch login` signs in as, with the device authorization grant
/// (`interfaces.md`).
const CH_CLIENT: &str = "ch";

/// How long taking a connection from the login module's pool waits.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long one of the login module's statements may run.
const STATEMENT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the readiness probe waits for the database.
const PROBE_LIMIT: Duration = Duration::from_secs(2);

/// How long, after SIGTERM or SIGINT, the `login` role lets requests in flight finish: the
/// default of `CODEHUB_SHUTDOWN_DEADLINE_SECONDS`, which the role does not take.
pub(crate) const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(25);

/// The login module's settings, which the `login` role takes and `all` takes too; `all` runs the
/// login module where `--login-issuer` is given (ADR 0108).
#[derive(Args)]
pub struct LoginOptions {
    /// The address the login module listens on, apart from the core's; port 0 takes any free port.
    #[arg(long, env = "CODEHUB_LOGIN_LISTEN", default_value = "127.0.0.1:8090")]
    pub login_listen: SocketAddr,
    /// The login module's issuer identifier: an https URL with no query, fragment or trailing
    /// slash, the tokens' `iss`, under which its discovery document is. Setting it runs the login
    /// module in `all` and has `migrate` apply schema `login`'s migrations.
    #[arg(long, env = "CODEHUB_LOGIN_ISSUER")]
    pub login_issuer: Option<String>,
    /// codehub's audience, the one `aud` of every access token the login module issues: the
    /// audience the core verifies tokens for (ADR 0028).
    #[arg(long, env = "CODEHUB_LOGIN_AUDIENCE")]
    pub login_audience: Option<String>,
    /// The URL of the database holding schema `login`, as a user with privileges on that schema
    /// alone.
    #[arg(long, env = "CODEHUB_LOGIN_POSTGRES_URL", hide_env_values = true)]
    pub login_postgres_url: Option<String>,
    /// The most connections the login module holds open to PostgreSQL.
    #[arg(long, env = "CODEHUB_LOGIN_POSTGRES_POOL_SIZE", default_value_t = 10)]
    pub login_postgres_pool_size: u32,
    /// The PEM file of the key access tokens are signed with, RSA or P-256: the login module's own
    /// key, whose public half its JWKS publishes.
    #[arg(long, env = "CODEHUB_LOGIN_KEY_FILE")]
    pub login_key_file: Option<PathBuf>,
    /// The key's id in the JWKS; unset names it by its RFC 7638 thumbprint.
    #[arg(long, env = "CODEHUB_LOGIN_KEY_ID")]
    pub login_key_id: Option<String>,
    /// The client id the core introspects tokens with (RFC 7662).
    #[arg(long, env = "CODEHUB_LOGIN_INTROSPECTION_CLIENT_ID")]
    pub login_introspection_client_id: Option<String>,
    /// That client's secret, sent with HTTP Basic.
    #[arg(
        long,
        env = "CODEHUB_LOGIN_INTROSPECTION_CLIENT_SECRET",
        hide_env_values = true
    )]
    pub login_introspection_client_secret: Option<String>,
    /// How long an access token is valid, in seconds, from 60 to 86400.
    #[arg(
        long,
        env = "CODEHUB_LOGIN_ACCESS_TOKEN_LIFETIME",
        default_value_t = 3_600,
        value_parser = clap::value_parser!(u32).range(60..=86_400)
    )]
    pub login_access_token_lifetime: u32,
}

impl fmt::Debug for LoginOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            login_listen,
            login_issuer,
            login_audience,
            login_postgres_url,
            login_postgres_pool_size,
            login_key_file,
            login_key_id,
            login_introspection_client_id,
            login_introspection_client_secret,
            login_access_token_lifetime,
        } = self;
        let redacted = |value: &Option<String>| value.as_ref().map(|_| crate::settings::REDACTED);
        f.debug_struct("LoginOptions")
            .field("login_listen", login_listen)
            .field("login_issuer", login_issuer)
            .field("login_audience", login_audience)
            .field("login_postgres_url", &redacted(login_postgres_url))
            .field("login_postgres_pool_size", login_postgres_pool_size)
            .field("login_key_file", login_key_file)
            .field("login_key_id", login_key_id)
            .field(
                "login_introspection_client_id",
                login_introspection_client_id,
            )
            .field(
                "login_introspection_client_secret",
                &redacted(login_introspection_client_secret),
            )
            .field("login_access_token_lifetime", login_access_token_lifetime)
            .finish()
    }
}

/// The setting of `migrate` that says the login module is configured, so that schema `login` is
/// migrated too.
#[derive(Args, Debug)]
pub struct LoginMigrationOptions {
    /// The login module's issuer identifier: given, `migrate` applies schema `login`'s migrations
    /// too.
    #[arg(long, env = "CODEHUB_LOGIN_ISSUER")]
    pub login_issuer: Option<String>,
}

/// The options of `login`.
#[derive(Args, Debug)]
pub struct LoginRoleOptions {
    #[command(flatten)]
    pub(crate) telemetry: TelemetryOptions,
    #[command(flatten)]
    pub(crate) login: LoginOptions,
}

/// The value of a setting the login module needs, or [`Error::MissingSetting`] naming it.
fn require<'a, T>(value: &'a Option<T>, setting: &'static str) -> Result<&'a T, Error> {
    value.as_ref().ok_or(Error::MissingSetting(setting))
}

/// The login module's settings, checked.
struct Configured {
    listen: SocketAddr,
    issuer: Issuer,
    audience: Audience,
    url: String,
    pool_size: u32,
    pem: Vec<u8>,
    key_id: Option<String>,
    introspection: IntrospectionClient,
    lifetimes: Lifetimes,
}

impl LoginOptions {
    /// Whether the login module is configured: its issuer is given.
    pub(crate) const fn is_set(&self) -> bool {
        self.login_issuer.is_some()
    }

    /// The settings checked and the key file read.
    fn configure(&self) -> Result<Configured, Error> {
        let issuer = require(&self.login_issuer, "--login-issuer (CODEHUB_LOGIN_ISSUER)")?
            .parse::<Issuer>()
            .map_err(|error| Error::Login(format!("CODEHUB_LOGIN_ISSUER: {error}")))?;
        let audience = require(
            &self.login_audience,
            "--login-audience (CODEHUB_LOGIN_AUDIENCE)",
        )?
        .parse::<Audience>()
        .map_err(|error| Error::Login(format!("CODEHUB_LOGIN_AUDIENCE: {error}")))?;
        let url = require(
            &self.login_postgres_url,
            "--login-postgres-url (CODEHUB_LOGIN_POSTGRES_URL)",
        )?
        .clone();
        let key_file = require(
            &self.login_key_file,
            "--login-key-file (CODEHUB_LOGIN_KEY_FILE)",
        )?;
        let pem = std::fs::read(key_file).map_err(|error| {
            Error::Login(format!(
                "reading the key file {} named by CODEHUB_LOGIN_KEY_FILE failed: {error}",
                key_file.display()
            ))
        })?;
        let client_id = require(
            &self.login_introspection_client_id,
            "--login-introspection-client-id (CODEHUB_LOGIN_INTROSPECTION_CLIENT_ID)",
        )?
        .parse::<ClientId>()
        .map_err(|error| Error::Login(format!("CODEHUB_LOGIN_INTROSPECTION_CLIENT_ID: {error}")))?;
        let secret = require(
            &self.login_introspection_client_secret,
            "--login-introspection-client-secret (CODEHUB_LOGIN_INTROSPECTION_CLIENT_SECRET)",
        )?;
        Ok(Configured {
            listen: self.login_listen,
            issuer,
            audience,
            url,
            pool_size: self.login_postgres_pool_size,
            pem,
            key_id: self.login_key_id.clone(),
            introspection: IntrospectionClient::new(client_id, secret),
            lifetimes: Lifetimes {
                access_token: self.login_access_token_lifetime,
                ..Lifetimes::default()
            },
        })
    }
}

/// Applies schema `login`'s migrations through `url`, the URL the core's migrations use, whose
/// user owns both schemas.
///
/// # Errors
///
/// [`Error::LoginDatabase`] where the database cannot be reached or a migration fails.
pub(crate) async fn migrate(url: &str) -> Result<(), Error> {
    let database = LoginDatabase::connect(LoginDatabaseOptions {
        url,
        pool_size: 1,
        acquire_timeout: Duration::from_secs(30),
        statement_timeout: Duration::ZERO,
    })
    .await
    .map_err(Error::LoginDatabase)?;
    database.migrate().await.map_err(Error::LoginDatabase)
}

/// The login module's routes, with the probes and `/metrics` over `scrape`, and the address they
/// are served on.
///
/// # Errors
///
/// [`Error::MissingSetting`] or [`Error::Login`] where a setting is missing or refused, and
/// [`Error::LoginDatabase`] where the database cannot be reached.
pub(crate) async fn server(
    options: &LoginOptions,
    scrape: Arc<dyn Scrape>,
) -> Result<(SocketAddr, axum::Router), Error> {
    let configured = options.configure()?;
    let signer: Arc<dyn Signer> = Arc::new(
        FileSigner::new(&configured.pem, configured.key_id.as_deref()).map_err(|error| {
            Error::Login(format!(
                "the key file named by CODEHUB_LOGIN_KEY_FILE holds no signing key: {error}"
            ))
        })?,
    );
    let clients = Clients::new(vec![Client::new(
        CH_CLIENT
            .parse::<ClientId>()
            .map_err(|error| Error::Login(format!("the client id {CH_CLIENT}: {error}")))?,
        Vec::new(),
        true,
    )])
    .map_err(|error| Error::Login(error.to_string()))?;
    let database = LoginDatabase::connect(LoginDatabaseOptions {
        url: &configured.url,
        pool_size: configured.pool_size,
        acquire_timeout: ACQUIRE_TIMEOUT,
        statement_timeout: STATEMENT_TIMEOUT,
    })
    .await
    .map_err(Error::LoginDatabase)?;
    let provider = Arc::new(Provider::new(
        Arc::new(PostgresGrantStore::new(&database)),
        Arc::new(JwtAccessTokenSigning::new(Arc::clone(&signer))),
        ProviderSettings {
            issuer: configured.issuer.clone(),
            audience: configured.audience,
            clients,
            introspection: configured.introspection,
            verification_uri: configured.issuer.url(DEVICE_VERIFICATION_PATH),
            lifetimes: configured.lifetimes,
        },
    ));
    let router = login_adapter_http::router(LoginRoutes {
        issuer: configured.issuer,
        device: provider.clone(),
        tokens: provider.clone(),
        introspection: provider,
        signer,
        readiness: Arc::new(LoginProbe {
            schema: Arc::new(database),
        }),
        clock: Arc::new(unix_now),
    });
    Ok((
        configured.listen,
        router.merge(adapter_http::metrics_router(scrape)),
    ))
}

/// What schema `login` must be for this binary.
#[async_trait::async_trait]
trait LoginSchema: Send + Sync {
    /// Whether every migration of schema `login` this binary embeds has been applied.
    async fn is_current(&self) -> Result<bool, LoginDatabaseError>;
}

#[async_trait::async_trait]
impl LoginSchema for LoginDatabase {
    async fn is_current(&self) -> Result<bool, LoginDatabaseError> {
        self.schema_is_current().await
    }
}

/// The `login` role's readiness: the database answers within [`PROBE_LIMIT`] and schema `login`
/// is not older than the binary, which the role does not migrate (ADR 0108).
struct LoginProbe {
    schema: Arc<dyn LoginSchema>,
}

#[async_trait::async_trait]
impl Readiness for LoginProbe {
    async fn check(&self) -> Result<(), NotReady> {
        match timeout(PROBE_LIMIT, self.schema.is_current()).await {
            Ok(Ok(true)) => Ok(()),
            Ok(Ok(false)) => Err(NotReady("schema login is older than this binary")),
            Ok(Err(_)) | Err(_) => Err(NotReady("PostgreSQL did not answer")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A schema answering `answer`.
    struct Answering(Result<bool, LoginDatabaseError>);

    #[async_trait::async_trait]
    impl LoginSchema for Answering {
        async fn is_current(&self) -> Result<bool, LoginDatabaseError> {
            self.0.clone()
        }
    }

    async fn check(answer: Result<bool, LoginDatabaseError>) -> Result<(), NotReady> {
        LoginProbe {
            schema: Arc::new(Answering(answer)),
        }
        .check()
        .await
    }

    #[tokio::test]
    async fn is_ready_only_while_schema_login_is_current() {
        assert_eq!(check(Ok(true)).await, Ok(()));
        assert_eq!(
            check(Ok(false)).await,
            Err(NotReady("schema login is older than this binary"))
        );
        assert_eq!(
            check(Err(LoginDatabaseError::Connect("down".to_owned()))).await,
            Err(NotReady("PostgreSQL did not answer"))
        );
    }

    fn options(issuer: Option<&str>) -> LoginOptions {
        LoginOptions {
            login_listen: "127.0.0.1:0".parse().unwrap(),
            login_issuer: issuer.map(str::to_owned),
            login_audience: Some("codehub".to_owned()),
            login_postgres_url: Some("postgres://login:pw@db.example/codehub".to_owned()),
            login_postgres_pool_size: 2,
            login_key_file: Some(PathBuf::from("/nowhere/login-key.pem")),
            login_key_id: None,
            login_introspection_client_id: Some("codehub".to_owned()),
            login_introspection_client_secret: Some("introspection-secret".to_owned()),
            login_access_token_lifetime: 3_600,
        }
    }

    #[test]
    fn refuses_an_issuer_that_is_not_https_before_reading_anything_else() {
        let refused = options(Some("http://login.example.com")).configure().err();
        assert!(
            matches!(&refused, Some(Error::Login(reason)) if reason.starts_with("CODEHUB_LOGIN_ISSUER")),
            "{refused:?}"
        );
        // The control: an https issuer passes, and the next refusal is the missing key file.
        let next = options(Some("https://login.example.com")).configure().err();
        assert!(
            matches!(&next, Some(Error::Login(reason)) if reason.contains("CODEHUB_LOGIN_KEY_FILE")),
            "{next:?}"
        );
    }

    #[test]
    fn names_the_missing_issuer() {
        assert!(!options(None).is_set());
        assert!(matches!(
            options(None).configure().err(),
            Some(Error::MissingSetting(
                "--login-issuer (CODEHUB_LOGIN_ISSUER)"
            ))
        ));
    }

    #[test]
    fn prints_neither_the_database_url_nor_the_introspection_secret() {
        let printed = format!("{:?}", options(Some("https://login.example.com")));

        assert!(printed.contains("login.example.com"));
        assert!(!printed.contains("pw@"));
        assert!(!printed.contains("introspection-secret"));
    }
}
