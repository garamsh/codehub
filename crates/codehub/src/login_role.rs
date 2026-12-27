//! The login module's composition (ADR 0108): its settings, the `login` role, which serves the
//! OpenID Connect provider and the pages on its own listening address and database connection,
//! the operator's command that invites an admin, and the migrations of schema `login`, which
//! `migrate` and `all` apply where the login module is configured.

use std::fmt;
use std::io::Write as _;
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use clap::Args;
use jwt_signer::{FileSigner, Signer};
use login::domain::passkey::relying_party::RelyingParty;
use login::domain::provider::client::{Client, ClientId, Clients, RedirectUri};
use login::domain::provider::issuer::{Audience, Issuer};
use login::port::driving::people::accounts::PeopleError;
use login::use_case::passkey::{PasskeySettings, Passkeys};
use login::use_case::people::{Accounts, PeopleSettings, invite_admin_as_operator};
use login::use_case::provider::{
    DEVICE_STARTS, IntrospectionClient, Lifetimes, Provider, ProviderSettings,
};
use login_adapter_http::{
    Bounds, DEVICE_VERIFICATION_PATH, INVITATION_PATH, LoginRoutes, NotReady, ProxyRange,
    Readiness, TrustedProxies,
};
use login_adapter_jwt::JwtTokenSigning;
use login_adapter_postgres::{
    LoginDatabase, LoginDatabaseError, LoginDatabaseOptions, PostgresGrantStore,
    PostgresPasskeyStore, PostgresPeopleStore,
};
use tokio::time::timeout;

use crate::overload::DEFAULT_IN_FLIGHT;
use crate::telemetry::TelemetryOptions;
use crate::{Error, unix_now};

/// The public client `ch login` signs in as, with the device authorization grant
/// (`interfaces.md`).
const CH_CLIENT: &str = "ch";

/// The public client the web screens sign people in as, with the authorization code grant
/// (issue #618, lead decision of 2026-12-27).
const WEB_CLIENT: &str = "codehub-web";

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
    /// The login module's issuer identifier: an https origin, with no path, the tokens' `iss`,
    /// under which its discovery document is. Setting it runs the login module in `all` and has
    /// `migrate` apply schema `login`'s migrations.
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
    /// How long a request to the login module may take, in seconds, before it is answered 503;
    /// the probes are not subject to it.
    #[arg(long, env = "CODEHUB_LOGIN_REQUEST_TIMEOUT_SECONDS", default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..=3600))]
    pub login_request_timeout_seconds: u64,
    /// The most requests the login module serves at once; one more is answered 503 with
    /// `Retry-After`. The probes are not counted.
    #[arg(long, env = "CODEHUB_LOGIN_MAX_IN_FLIGHT", default_value_t = DEFAULT_IN_FLIGHT)]
    pub login_max_in_flight: NonZeroUsize,
    /// The proxies in front of the login module, as addresses or blocks (`10.0.0.0/8`) separated
    /// by commas, whose `X-Forwarded-For` names where a request came from; none by default, so
    /// that each request is taken to come from its peer.
    #[arg(
        long,
        env = "CODEHUB_LOGIN_TRUSTED_PROXIES",
        value_delimiter = ',',
        num_args = 0..
    )]
    pub login_trusted_proxies: Vec<String>,
    /// Where the web screens take their sign-in's answer: the redirect URIs of the client
    /// `codehub-web`, separated by commas, each https or http to this machine, which a request
    /// must name character for character. None by default, so that no such client is served.
    #[arg(
        long,
        env = "CODEHUB_LOGIN_WEB_REDIRECT_URIS",
        value_delimiter = ',',
        num_args = 0..
    )]
    pub login_web_redirect_uris: Vec<String>,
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
            login_request_timeout_seconds,
            login_max_in_flight,
            login_trusted_proxies,
            login_web_redirect_uris,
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
            .field(
                "login_request_timeout_seconds",
                login_request_timeout_seconds,
            )
            .field("login_max_in_flight", login_max_in_flight)
            .field("login_trusted_proxies", login_trusted_proxies)
            .field("login_web_redirect_uris", login_web_redirect_uris)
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

/// The options of `login-invite-admin`.
#[derive(Args)]
pub struct LoginInviteAdminOptions {
    #[command(flatten)]
    pub(crate) telemetry: TelemetryOptions,
    /// The name of the admin invited, as the pages show it.
    #[arg(long)]
    pub(crate) name: String,
    /// The login module's issuer identifier, under which the link is.
    #[arg(long, env = "CODEHUB_LOGIN_ISSUER")]
    pub(crate) login_issuer: Option<String>,
    /// The URL of the database holding schema `login`, as the login role connects.
    #[arg(long, env = "CODEHUB_LOGIN_POSTGRES_URL", hide_env_values = true)]
    pub(crate) login_postgres_url: Option<String>,
}

impl fmt::Debug for LoginInviteAdminOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            telemetry,
            name,
            login_issuer,
            login_postgres_url,
        } = self;
        f.debug_struct("LoginInviteAdminOptions")
            .field("telemetry", telemetry)
            .field("name", name)
            .field("login_issuer", login_issuer)
            .field(
                "login_postgres_url",
                &login_postgres_url
                    .as_ref()
                    .map(|_| crate::settings::REDACTED),
            )
            .finish()
    }
}

/// The value of a setting the login module needs, or [`Error::MissingSetting`] naming it.
fn require<'a, T>(value: &'a Option<T>, setting: &'static str) -> Result<&'a T, Error> {
    value.as_ref().ok_or(Error::MissingSetting(setting))
}

/// The issuer and database URL among the settings, the issuer checked.
fn issuer_of(setting: &Option<String>) -> Result<Issuer, Error> {
    require(setting, "--login-issuer (CODEHUB_LOGIN_ISSUER)")?
        .parse::<Issuer>()
        .map_err(|error| Error::Login(format!("CODEHUB_LOGIN_ISSUER: {error}")))
}

/// The database URL among the settings.
fn url_of(setting: &Option<String>) -> Result<&String, Error> {
    require(setting, "--login-postgres-url (CODEHUB_LOGIN_POSTGRES_URL)")
}

/// The login module's settings, checked.
struct Configured {
    listen: SocketAddr,
    issuer: Issuer,
    relying_party: RelyingParty,
    trusted_proxies: TrustedProxies,
    clients: Clients,
    audience: Audience,
    url: String,
    pool_size: u32,
    pem: Vec<u8>,
    key_id: Option<String>,
    introspection: IntrospectionClient,
    lifetimes: Lifetimes,
    bounds: Bounds,
}

/// The clients served: `ch`, and `codehub-web` where `web_redirect_uris` name where it takes its
/// answers.
fn clients(web_redirect_uris: &[String]) -> Result<Clients, Error> {
    let client = |id: &str, redirect_uris, device_grant| {
        id.parse::<ClientId>()
            .map(|id| Client::new(id, redirect_uris, device_grant))
            .map_err(|error| Error::Login(format!("the client id {id}: {error}")))
    };
    let mut clients = vec![client(CH_CLIENT, Vec::new(), true)?];
    let redirect_uris = web_redirect_uris
        .iter()
        .map(|written| written.trim())
        .filter(|written| !written.is_empty())
        .map(|written| {
            written.parse::<RedirectUri>().map_err(|error| {
                Error::Login(format!(
                    "CODEHUB_LOGIN_WEB_REDIRECT_URIS: {written}: {error}"
                ))
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if !redirect_uris.is_empty() {
        clients.push(client(WEB_CLIENT, redirect_uris, false)?);
    }
    Clients::new(clients).map_err(|error| Error::Login(error.to_string()))
}

impl LoginOptions {
    /// Whether the login module is configured: its issuer is given.
    pub(crate) const fn is_set(&self) -> bool {
        self.login_issuer.is_some()
    }

    /// The settings checked and the key file read.
    fn configure(&self) -> Result<Configured, Error> {
        let issuer = issuer_of(&self.login_issuer)?;
        // The passkeys are bound to the issuer's host, so an issuer that names no domain signs
        // nobody in with one (issue #470, lead decision of 2026-12-26 15:30Z).
        let relying_party = RelyingParty::of_issuer(&issuer).map_err(|error| {
            Error::Login(format!(
                "CODEHUB_LOGIN_ISSUER gives no passkey relying party: {error}"
            ))
        })?;
        let trusted_proxies = self
            .login_trusted_proxies
            .iter()
            .filter(|written| !written.trim().is_empty())
            .map(|written| written.trim().parse::<ProxyRange>())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| Error::Login(format!("CODEHUB_LOGIN_TRUSTED_PROXIES: {error}")))?;
        let clients = clients(&self.login_web_redirect_uris)?;
        let audience = require(
            &self.login_audience,
            "--login-audience (CODEHUB_LOGIN_AUDIENCE)",
        )?
        .parse::<Audience>()
        .map_err(|error| Error::Login(format!("CODEHUB_LOGIN_AUDIENCE: {error}")))?;
        // An ID token's audience is its client's id, so one named as the core's would have the
        // core take ID tokens for access tokens.
        if [CH_CLIENT, WEB_CLIENT].contains(&audience.as_str()) {
            return Err(Error::Login(format!(
                "CODEHUB_LOGIN_AUDIENCE: {} is a client's id, which is the audience of its ID tokens",
                audience.as_str()
            )));
        }
        let url = url_of(&self.login_postgres_url)?.clone();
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
        // An empty secret would let anyone who knows the client id introspect.
        if secret.trim().is_empty() {
            return Err(Error::Login(
                "CODEHUB_LOGIN_INTROSPECTION_CLIENT_SECRET is empty".to_owned(),
            ));
        }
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
        Ok(Configured {
            listen: self.login_listen,
            issuer,
            relying_party,
            trusted_proxies: TrustedProxies::new(trusted_proxies),
            clients,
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
            bounds: Bounds {
                max_in_flight: self.login_max_in_flight,
                request_timeout: Duration::from_secs(self.login_request_timeout_seconds),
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

/// Invites an admin called as `options` say and prints the link that accepts the invitation, once
/// and for an hour, alone on standard output. The log says that the command ran, not the link.
///
/// # Errors
///
/// [`Error::MissingSetting`] or [`Error::Login`] where a setting is missing or refused,
/// [`Error::LoginDatabase`] where the database cannot be reached, and [`Error::LoginInvitation`]
/// where the invitation cannot be kept or its link printed.
pub(crate) async fn invite_admin(options: &LoginInviteAdminOptions) -> Result<(), Error> {
    let issuer = issuer_of(&options.login_issuer)?;
    let database = LoginDatabase::connect(LoginDatabaseOptions {
        url: url_of(&options.login_postgres_url)?,
        pool_size: 1,
        acquire_timeout: ACQUIRE_TIMEOUT,
        statement_timeout: STATEMENT_TIMEOUT,
    })
    .await
    .map_err(Error::LoginDatabase)?;
    let store = PostgresPeopleStore::new(&database);
    let token = invite_admin_as_operator(&store, &options.name, unix_now())
        .await
        .map_err(|error| match error {
            PeopleError::InvalidName(reason) => Error::Login(format!("--name: {reason}")),
            error @ (PeopleError::NotSignedIn
            | PeopleError::NotRecent
            | PeopleError::NotAdmin
            | PeopleError::UnknownInvitation
            | PeopleError::UnknownPerson
            | PeopleError::UnknownCode
            | PeopleError::TooManyAttempts
            | PeopleError::Entropy
            | PeopleError::Store(_)) => Error::LoginInvitation(error.to_string()),
        })?;
    tracing::info!(name = %options.name, "an admin was invited by the operator's command");
    let link = issuer.url(&format!("{INVITATION_PATH}?token={}", token.as_str()));
    writeln!(std::io::stdout(), "{link}")
        .map_err(|error| Error::LoginInvitation(format!("printing the link: {error}")))
}

/// The login module's routes and pages, with the probes, and the address they are served on. `/metrics` is
/// not among them: the `login` role serves it beside them, and `all` on its own addresses
/// (ADR 0125).
///
/// # Errors
///
/// [`Error::MissingSetting`] or [`Error::Login`] where a setting is missing or refused, and
/// [`Error::LoginDatabase`] where the database cannot be reached.
pub(crate) async fn server(options: &LoginOptions) -> Result<(SocketAddr, axum::Router), Error> {
    let configured = options.configure()?;
    let signer: Arc<dyn Signer> = Arc::new(
        FileSigner::new(&configured.pem, configured.key_id.as_deref()).map_err(|error| {
            Error::Login(format!(
                "the key file named by CODEHUB_LOGIN_KEY_FILE holds no signing key: {error}"
            ))
        })?,
    );
    let database = LoginDatabase::connect(LoginDatabaseOptions {
        url: &configured.url,
        pool_size: configured.pool_size,
        acquire_timeout: ACQUIRE_TIMEOUT,
        statement_timeout: STATEMENT_TIMEOUT,
    })
    .await
    .map_err(Error::LoginDatabase)?;
    let people_store = Arc::new(PostgresPeopleStore::new(&database));
    let provider = Arc::new(Provider::new(
        Arc::new(PostgresGrantStore::new(&database)),
        Arc::new(JwtTokenSigning::new(Arc::clone(&signer))),
        people_store.clone(),
        ProviderSettings {
            issuer: configured.issuer.clone(),
            audience: configured.audience,
            clients: configured.clients,
            introspection: configured.introspection,
            verification_uri: configured.issuer.url(DEVICE_VERIFICATION_PATH),
            lifetimes: configured.lifetimes,
            device_starts: DEVICE_STARTS,
        },
    ));
    let people = Arc::new(Accounts::new(
        people_store.clone(),
        provider.clone(),
        PeopleSettings::default(),
    ));
    let passkeys = Arc::new(Passkeys::new(
        Arc::new(PostgresPasskeyStore::new(&database)),
        people_store,
        PasskeySettings::new(configured.relying_party.clone()),
    ));
    let router = login_adapter_http::router(LoginRoutes {
        issuer: configured.issuer,
        authorization: provider.clone(),
        device: provider.clone(),
        tokens: provider.clone(),
        introspection: provider,
        people,
        passkeys: passkeys.clone(),
        own_passkeys: passkeys,
        relying_party: configured.relying_party,
        trusted_proxies: configured.trusted_proxies,
        signer,
        readiness: Arc::new(LoginProbe {
            schema: Arc::new(database),
        }),
        clock: Arc::new(unix_now),
        bounds: configured.bounds,
    });
    Ok((configured.listen, router))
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
            login_request_timeout_seconds: 60,
            login_max_in_flight: DEFAULT_IN_FLIGHT,
            login_trusted_proxies: Vec::new(),
            login_web_redirect_uris: Vec::new(),
        }
    }

    #[test]
    fn refuses_an_issuer_with_a_path_naming_it() {
        let refused = options(Some("https://login.example.com/codehub"))
            .configure()
            .err();
        assert!(
            matches!(&refused, Some(Error::Login(reason)) if reason.starts_with("CODEHUB_LOGIN_ISSUER") && reason.contains("no path")),
            "{refused:?}"
        );
    }

    #[test]
    fn serves_the_web_client_only_where_it_is_given_redirect_uris() {
        let none = clients(&[String::new()]).unwrap();
        assert!(none.get("codehub-web").is_none());
        assert!(none.get("ch").is_some());

        let uri = "https://codehub.example.com/auth/callback";
        let served = clients(&[uri.to_owned(), " http://127.0.0.1:8400/callback".to_owned()]);
        let served = served.unwrap();
        let web = served.get("codehub-web").unwrap();
        assert!(web.redirect_uri(uri).is_some());
        assert!(web.redirect_uri("http://127.0.0.1:8400/callback").is_some());
        assert!(!web.takes_device_grant());

        for written in [
            "http://codehub.example.com/auth/callback",
            "https://codehub.example.com/auth/callback#x",
            "/auth/callback",
        ] {
            let refused = LoginOptions {
                login_web_redirect_uris: vec![uri.to_owned(), written.to_owned()],
                ..options(Some("https://login.example.com"))
            }
            .configure()
            .err();
            assert!(
                matches!(&refused, Some(Error::Login(reason)) if reason.starts_with("CODEHUB_LOGIN_WEB_REDIRECT_URIS")),
                "{written}: {refused:?}"
            );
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
    fn refuses_to_start_on_an_issuer_that_gives_no_passkey_relying_party() {
        for issuer in [
            "https://192.0.2.10",
            "https://[2001:db8::1]",
            "https://user@login.example.com",
        ] {
            let refused = options(Some(issuer)).configure().err();
            assert!(
                matches!(&refused, Some(Error::Login(reason)) if reason.starts_with("CODEHUB_LOGIN_ISSUER gives no passkey relying party")),
                "{issuer}: {refused:?}"
            );
        }
        // The control: a domain passes, and the next refusal is the missing key file.
        let next = options(Some("https://login.example.com")).configure().err();
        assert!(
            matches!(&next, Some(Error::Login(reason)) if reason.contains("CODEHUB_LOGIN_KEY_FILE")),
            "{next:?}"
        );
    }

    #[test]
    fn refuses_an_audience_that_is_a_clients_id() {
        for audience in ["ch", "codehub-web"] {
            let refused = LoginOptions {
                login_audience: Some(audience.to_owned()),
                ..options(Some("https://login.example.com"))
            }
            .configure()
            .err();
            assert!(
                matches!(&refused, Some(Error::Login(reason)) if reason.starts_with("CODEHUB_LOGIN_AUDIENCE")),
                "{audience}: {refused:?}"
            );
        }
    }

    #[test]
    fn refuses_a_trusted_proxy_that_is_no_address_or_block() {
        for written in ["10.0.0.1/33", "proxy.example", "10.0.0.1/8", "10.0.0.0/+8"] {
            let refused = LoginOptions {
                login_trusted_proxies: vec!["10.0.0.9".to_owned(), written.to_owned()],
                ..options(Some("https://login.example.com"))
            }
            .configure()
            .err();
            assert!(
                matches!(&refused, Some(Error::Login(reason)) if reason.starts_with("CODEHUB_LOGIN_TRUSTED_PROXIES")),
                "{written}: {refused:?}"
            );
        }
        // The control: addresses and blocks pass, and the next refusal is the missing key file.
        let next = LoginOptions {
            login_trusted_proxies: vec!["10.0.0.9".to_owned(), " 2001:db8::/32".to_owned()],
            ..options(Some("https://login.example.com"))
        }
        .configure()
        .err();
        assert!(
            matches!(&next, Some(Error::Login(reason)) if reason.contains("CODEHUB_LOGIN_KEY_FILE")),
            "{next:?}"
        );
    }

    #[test]
    fn refuses_an_empty_or_blank_introspection_secret() {
        for secret in ["", " \t "] {
            let refused = LoginOptions {
                login_introspection_client_secret: Some(secret.to_owned()),
                ..options(Some("https://login.example.com"))
            }
            .configure()
            .err();
            assert!(
                matches!(&refused, Some(Error::Login(reason)) if reason.contains("CODEHUB_LOGIN_INTROSPECTION_CLIENT_SECRET")),
                "{secret:?}: {refused:?}"
            );
        }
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
