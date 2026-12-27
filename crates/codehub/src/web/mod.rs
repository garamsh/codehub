//! The `web` role (ADR 0127): it serves the web screens' static files, signs people in as an
//! OpenID Connect client of the issuer, keeps their tokens in one sealed cookie and forwards the
//! screens' requests to `/v1` with the person's token. It is a guest of the public API and opens
//! no database.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use clap::{Args, ValueEnum};
use jwt_signer::{Signer, Transit};

use crate::settings::{SignerKind, SignerMode, TransitOptions, select_transit, transit_session};
use crate::telemetry::TelemetryOptions;
use crate::{Error, unix_now};

mod issuer;
mod routes;
mod session;

use issuer::{IssuerClient, Registration};
use routes::{Clock, Refreshes, Web};
use session::{Sealer, Sessions};

/// How long a request the role makes to the issuer, the API or the object store may take.
const OUTBOUND_TIMEOUT: Duration = Duration::from_secs(30);

/// The Transit key that signs the assertions where `--web-client-transit-key` is not given.
const CLIENT_TRANSIT_KEY: &str = "codehub-web-client";

/// How long, after SIGTERM or SIGINT, the role lets requests in flight finish.
pub(crate) const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(25);

/// The web role's settings, which `web` takes and `all` takes too; `all` runs the role where
/// `--web-public-url` is given (ADR 0127).
#[derive(Args, Debug)]
pub struct WebOptions {
    /// The address the web role listens on, apart from the core's; port 0 takes any free port.
    #[arg(long, env = "CODEHUB_WEB_LISTEN", default_value = "127.0.0.1:8070")]
    pub web_listen: SocketAddr,
    /// The screens' public origin, such as `https://codehub.garam.sh`: `https`, or `http` for a
    /// loopback host, with no path. Setting it runs the web role in `all`.
    #[arg(long, env = "CODEHUB_WEB_PUBLIC_URL")]
    pub web_public_url: Option<String>,
    /// The base URL under which the API serves `/v1`, such as `http://codehub-api:8080`.
    #[arg(long, env = "CODEHUB_WEB_API_URL")]
    pub web_api_url: Option<String>,
    /// The directory holding the built app: `index.html` and `assets/`.
    #[arg(
        long,
        env = "CODEHUB_WEB_ROOT",
        default_value = "/usr/share/codehub/web"
    )]
    pub web_root: PathBuf,
    /// The issuer people sign in at: its identifier, under which its discovery document is.
    #[arg(long, env = "CODEHUB_WEB_ISSUER")]
    pub web_issuer: Option<String>,
    /// The client id the role signs in as, with PKCE.
    #[arg(long, env = "CODEHUB_WEB_CLIENT_ID")]
    pub web_client_id: Option<String>,
    /// How the role authenticates to the issuer: as a public client (`none`) or by an assertion
    /// it signs (`private-key-jwt`, RFC 7523).
    #[arg(long, env = "CODEHUB_WEB_CLIENT_AUTH", value_enum, default_value_t = WebClientAuth::None)]
    pub web_client_auth: WebClientAuth,
    /// Where the key that signs the assertions is held, for `--web-client-auth
    /// private-key-jwt`: a file (`file`) or OpenBao Transit (`transit`).
    #[arg(long, env = "CODEHUB_WEB_CLIENT_SIGNER", value_enum)]
    pub web_client_signer: Option<SignerKind>,
    /// The path of the PEM PKCS#8 private key that signs the assertions, for
    /// `--web-client-signer file`.
    #[arg(long, env = "CODEHUB_WEB_CLIENT_KEY_FILE")]
    pub web_client_key_file: Option<PathBuf>,
    /// The `kid` of the key file, where a name other than its RFC 7638 thumbprint is registered
    /// at the issuer; for `--web-client-signer file`.
    #[arg(long, env = "CODEHUB_WEB_CLIENT_KEY_ID")]
    pub web_client_key_id: Option<String>,
    /// The Transit key that signs the assertions, for `--web-client-signer transit`, with the
    /// Transit settings every key shares; `codehub-web-client` where it is not given.
    #[arg(long, env = "CODEHUB_WEB_CLIENT_TRANSIT_KEY")]
    pub web_client_transit_key: Option<String>,
    /// The scope asked for at sign-in.
    #[arg(
        long,
        env = "CODEHUB_WEB_SCOPE",
        default_value = "openid offline_access"
    )]
    pub web_scope: String,
    /// The `resource` asked for at sign-in (RFC 8707); unset, none is sent.
    #[arg(long, env = "CODEHUB_WEB_RESOURCE")]
    pub web_resource: Option<String>,
    /// codehub's audience, the one `aud` the access tokens the role keeps may carry.
    #[arg(long, env = "CODEHUB_WEB_AUDIENCE")]
    pub web_audience: Option<String>,
    /// What seals the session cookie: a key file or a Transit key.
    #[arg(long, env = "CODEHUB_WEB_SEALER", value_enum)]
    pub web_sealer: Option<WebSealerKind>,
    /// The file holding the standard base64 form of the 256-bit key that seals the session
    /// cookie, for `--web-sealer file`.
    #[arg(long, env = "CODEHUB_WEB_KEY_FILE")]
    pub web_key_file: Option<PathBuf>,
    /// The Transit key that seals the session cookie, for `--web-sealer transit`, with the Transit
    /// settings every key shares.
    #[arg(long, env = "CODEHUB_WEB_TRANSIT_KEY", default_value = "codehub-web")]
    pub web_transit_key: String,
    /// How long a session lasts after signing in, in seconds, from 300 to 2592000.
    #[arg(
        long,
        env = "CODEHUB_WEB_SESSION_LIFETIME_SECONDS",
        default_value_t = 43_200,
        value_parser = clap::value_parser!(u32).range(300..=2_592_000)
    )]
    pub web_session_lifetime_seconds: u32,
    /// The URL of garam that the top bar links to; unset, it shows no link.
    #[arg(long, env = "CODEHUB_WEB_GARAM_URL")]
    pub web_garam_url: Option<String>,
}

/// How the web role authenticates to the issuer (ADR 0127).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum WebClientAuth {
    /// As a public client, by PKCE alone.
    None,
    /// By an assertion signed for each request to the token and revocation endpoints.
    PrivateKeyJwt,
}

/// What seals the session cookie (ADR 0127).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum WebSealerKind {
    /// A 256-bit key in a file, with AES-256-GCM.
    File,
    /// A key in OpenBao Transit.
    Transit,
}

/// The options of `web`.
#[derive(Args, Debug)]
pub struct WebRoleOptions {
    #[command(flatten)]
    pub(crate) telemetry: TelemetryOptions,
    #[command(flatten)]
    pub(crate) web: WebOptions,
    #[command(flatten)]
    pub(crate) transit: TransitOptions,
    /// The address the probes and `/metrics` are served on, alone: the role's listening address
    /// is public, so it serves neither.
    #[arg(long, env = "CODEHUB_METRICS_LISTEN")]
    pub(crate) metrics_listen: SocketAddr,
}

impl WebOptions {
    /// Whether the web role is configured: its public origin is given.
    pub(crate) const fn is_set(&self) -> bool {
        self.web_public_url.is_some()
    }

    /// The Transit key the client's assertions are signed with where they are signed in Transit.
    pub(crate) fn client_transit_key(&self) -> &str {
        self.web_client_transit_key
            .as_deref()
            .unwrap_or(CLIENT_TRANSIT_KEY)
    }
}

/// The value of a setting the web role needs, or [`Error::MissingSetting`] naming it.
fn require<'a>(value: &'a Option<String>, setting: &'static str) -> Result<&'a str, Error> {
    value.as_deref().ok_or(Error::MissingSetting(setting))
}

/// The origin `url` names, `scheme://host[:port]`, where it is `https`, or `http` with a loopback
/// host, and has no path but `/`, no query and no fragment.
fn origin_of(url: &str, setting: &str) -> Result<String, Error> {
    let refused = |reason: &str| Error::Web(format!("{setting}: {reason}"));
    let (scheme, rest) = url.split_once("://").ok_or_else(|| refused("not a URL"))?;
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.is_empty() || authority.contains(['/', '?', '#', '@']) {
        return Err(refused("an origin has no path, query, fragment or user"));
    }
    let host = authority
        .rsplit_once(':')
        .filter(|(_, port)| port.bytes().all(|byte| byte.is_ascii_digit()))
        .map_or(authority, |(host, _)| host);
    match scheme {
        "https" => {}
        "http" if matches!(host, "localhost" | "127.0.0.1" | "[::1]") => {}
        _ => return Err(refused("https, or http on a loopback host")),
    }
    Ok(format!("{scheme}://{}", authority.to_ascii_lowercase()))
}

/// A URL the role calls: `http` or `https`, without a trailing slash.
fn base_url(url: &str, setting: &str) -> Result<String, Error> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(Error::Web(format!("{setting}: an http or https URL")));
    }
    Ok(url.trim_end_matches('/').to_owned())
}

/// Builds the web role from `options`, with the Transit session `transit` where the cookie is
/// sealed there: the listening address, the router of the screens and the readiness that holds
/// until the issuer's discovery document has been read once, and the task that reads it.
pub(crate) fn server(options: &WebOptions, transit: &TransitOptions) -> Result<Built, Error> {
    let origin = origin_of(
        require(
            &options.web_public_url,
            "--web-public-url (CODEHUB_WEB_PUBLIC_URL)",
        )?,
        "CODEHUB_WEB_PUBLIC_URL",
    )?;
    let api = base_url(
        require(&options.web_api_url, "--web-api-url (CODEHUB_WEB_API_URL)")?,
        "CODEHUB_WEB_API_URL",
    )?;
    let issuer = require(&options.web_issuer, "--web-issuer (CODEHUB_WEB_ISSUER)")?;
    base_url(issuer, "CODEHUB_WEB_ISSUER")?;
    let client_id = require(
        &options.web_client_id,
        "--web-client-id (CODEHUB_WEB_CLIENT_ID)",
    )?;
    let audience = require(
        &options.web_audience,
        "--web-audience (CODEHUB_WEB_AUDIENCE)",
    )?;
    let garam = options
        .web_garam_url
        .as_deref()
        .map(|url| base_url(url, "CODEHUB_WEB_GARAM_URL"))
        .transpose()?;
    let sealer = sealer(options, transit)?;
    let signer = client_signer(options, transit)?;
    let http = |redirects: bool| {
        let policy = if redirects {
            reqwest::redirect::Policy::default()
        } else {
            reqwest::redirect::Policy::none()
        };
        reqwest::Client::builder()
            .timeout(OUTBOUND_TIMEOUT)
            .redirect(policy)
            .build()
            .map_err(|error| Error::Web(format!("the HTTP client: {error}")))
    };
    let issuer = Arc::new(IssuerClient::new(
        http(false)?,
        Registration {
            issuer: issuer.to_owned(),
            client_id: client_id.to_owned(),
            redirect_uri: format!("{origin}/auth/callback"),
            scope: options.web_scope.clone(),
            resource: options.web_resource.clone(),
            audience: audience.to_owned(),
            signer,
        },
    ));
    let web = Arc::new(Web {
        origin,
        api,
        root: options.web_root.clone(),
        garam,
        lifetime: i64::from(options.web_session_lifetime_seconds),
        issuer: Arc::clone(&issuer),
        sessions: Sessions::new(sealer),
        http: http(false)?,
        clock: Clock(Arc::new(unix_now)),
        refreshes: Refreshes::default(),
    });
    Ok(Built {
        listen: options.web_listen,
        router: routes::router(web),
        readiness: Arc::new(issuer::Ready(Arc::clone(&issuer))),
        discovering: Box::pin(async move { issuer.discover_while_running().await }),
    })
}

/// The web role built, not yet serving.
pub(crate) struct Built {
    pub(crate) listen: SocketAddr,
    pub(crate) router: axum::Router,
    pub(crate) readiness: Arc<dyn adapter_http::Readiness>,
    pub(crate) discovering: crate::Background,
}

/// What signs the role's assertions to the issuer, none where it is a public client. A signer
/// or a key given beside `none` is refused, so that a role meant to sign does not run as a
/// public client, and a key id or a Transit key name given empty names no key.
fn client_signer(
    options: &WebOptions,
    transit: &TransitOptions,
) -> Result<Option<Arc<dyn Signer>>, Error> {
    for (value, setting) in [
        (&options.web_client_key_id, "CODEHUB_WEB_CLIENT_KEY_ID"),
        (
            &options.web_client_transit_key,
            "CODEHUB_WEB_CLIENT_TRANSIT_KEY",
        ),
    ] {
        if value.as_deref() == Some("") {
            return Err(Error::Web(format!("{setting}: empty")));
        }
    }
    if options.web_client_transit_key.is_some()
        && options.web_client_signer != Some(SignerKind::Transit)
    {
        return Err(Error::IncompatibleSettings(
            "CODEHUB_WEB_CLIENT_TRANSIT_KEY goes with CODEHUB_WEB_CLIENT_SIGNER=transit",
        ));
    }
    if options.web_client_auth == WebClientAuth::None {
        if options.web_client_signer.is_some()
            || options.web_client_key_file.is_some()
            || options.web_client_key_id.is_some()
        {
            return Err(Error::IncompatibleSettings(
                "CODEHUB_WEB_CLIENT_SIGNER, CODEHUB_WEB_CLIENT_KEY_FILE and \
                 CODEHUB_WEB_CLIENT_KEY_ID go with CODEHUB_WEB_CLIENT_AUTH=private-key-jwt; \
                 with none the role is a public client",
            ));
        }
        return Ok(None);
    }
    let mode = match options.web_client_signer {
        None => {
            return Err(Error::MissingSetting(
                "--web-client-signer (CODEHUB_WEB_CLIENT_SIGNER)",
            ));
        }
        Some(SignerKind::File) => {
            let path = options
                .web_client_key_file
                .as_ref()
                .ok_or(Error::MissingSetting(
                    "--web-client-key-file (CODEHUB_WEB_CLIENT_KEY_FILE)",
                ))?;
            let pem = std::fs::read(path).map_err(|error| {
                Error::Web(format!(
                    "reading {} named by CODEHUB_WEB_CLIENT_KEY_FILE: {error}",
                    path.display()
                ))
            })?;
            SignerMode::File {
                pem,
                kid: options.web_client_key_id.clone(),
            }
        }
        Some(SignerKind::Transit) => {
            if options.web_client_key_file.is_some() || options.web_client_key_id.is_some() {
                return Err(Error::IncompatibleSettings(
                    "CODEHUB_WEB_CLIENT_KEY_FILE and CODEHUB_WEB_CLIENT_KEY_ID go with \
                     CODEHUB_WEB_CLIENT_SIGNER=file, not transit",
                ));
            }
            if options.web_sealer == Some(WebSealerKind::Transit)
                && options.client_transit_key() == options.web_transit_key
            {
                return Err(Error::IncompatibleSettings(
                    "CODEHUB_WEB_CLIENT_TRANSIT_KEY and CODEHUB_WEB_TRANSIT_KEY name the same \
                     Transit key; the signer and the sealer each have a key of their own",
                ));
            }
            select_transit(transit, options.client_transit_key())?
        }
    };
    crate::signer_of(mode, OUTBOUND_TIMEOUT).map(Some)
}

/// The sealer `options` select; the role does not start without one.
fn sealer(options: &WebOptions, transit: &TransitOptions) -> Result<Sealer, Error> {
    match options.web_sealer {
        None => Err(Error::MissingSetting("--web-sealer (CODEHUB_WEB_SEALER)")),
        Some(WebSealerKind::File) => {
            let path = options.web_key_file.as_ref().ok_or(Error::MissingSetting(
                "--web-key-file (CODEHUB_WEB_KEY_FILE)",
            ))?;
            Sealer::read_key_file(path).map_err(Error::Web)
        }
        Some(WebSealerKind::Transit) => {
            if options.web_key_file.is_some() {
                return Err(Error::IncompatibleSettings(
                    "CODEHUB_WEB_KEY_FILE goes with CODEHUB_WEB_SEALER=file, not transit",
                ));
            }
            let (settings, ca) = transit_session(transit)?;
            let http =
                oauth_client::http_client(ca.as_ref(), OUTBOUND_TIMEOUT).map_err(Error::Web)?;
            Ok(Sealer::Transit {
                transit: Transit::new(http, settings),
                key: options.web_transit_key.clone(),
            })
        }
    }
}

#[cfg(test)]
mod tests;
