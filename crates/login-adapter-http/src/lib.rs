//! The login module over HTTP (ADR 0108), on the `login` role's own listening address: its
//! OpenID Connect provider (step 1), with discovery and the JWKS, the authorization, device
//! authorization and token endpoints and introspection; the pages where people sign in, accept an
//! invitation, register a passkey, approve a client or a device and where admins invite and
//! suspend people (step 2); and the probes.

mod account;
mod authorization;
mod bound;
mod device;
mod discovery;
mod form;
mod forwarded;
mod health;
mod introspection;
mod invitation;
mod pages;
mod people;
mod session;
mod sign_in;
mod token;
mod verification;
mod webauthn;

use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post};
use bound::InFlight;
use jwt_signer::Signer;
use login::domain::passkey::relying_party::RelyingParty;
use login::domain::provider::issuer::Issuer;
use login::port::driving::passkey::ceremonies::Ceremonies;
use login::port::driving::passkey::own_passkeys::OwnPasskeys;
use login::port::driving::people::accounts::People;
use login::port::driving::provider::authorization_flow::AuthorizationFlow;
use login::port::driving::provider::device_flow::DeviceFlow;
use login::port::driving::provider::introspection::Introspection;
use login::port::driving::provider::tokens::Tokens;

pub use bound::Bounds;
pub use forwarded::{InvalidProxyRange, ProxyRange, TrustedProxies};
pub use health::{NotReady, Readiness};

/// Where the discovery document is (OpenID Connect Discovery 1.0, section 4).
pub const DISCOVERY_PATH: &str = "/.well-known/openid-configuration";

/// Where the public keys are, as the core publishes its own (ADR 0068).
pub const JWKS_PATH: &str = "/.well-known/jwks.json";

/// The authorization endpoint (RFC 6749, section 3.1), a page.
pub const AUTHORIZATION_PATH: &str = "/authorize";

/// The token endpoint (RFC 6749, section 3.2).
pub const TOKEN_PATH: &str = "/oauth/token";

/// The device authorization endpoint (RFC 8628, section 3.1).
pub const DEVICE_AUTHORIZATION_PATH: &str = "/oauth/device_authorization";

/// The revocation endpoint (RFC 7009, section 2), where issue #630 puts it.
pub const REVOCATION_PATH: &str = "/revoke";

/// The introspection endpoint (RFC 7662, section 2).
pub const INTROSPECTION_PATH: &str = "/oauth/introspect";

/// Where the link of an invitation goes, followed by its token.
pub const INVITATION_PATH: &str = "/invitation";

/// Where a person types a user code, the device authorization's `verification_uri`.
pub const DEVICE_VERIFICATION_PATH: &str = "/device";

/// The largest request body the provider's endpoints read: every request there is a short form.
const BODY_LIMIT: usize = 16 * 1024;

/// The current Unix time, in seconds, which the composition site supplies.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// What the routes are served from.
pub struct LoginRoutes {
    /// The issuer identifier, under which every endpoint is.
    pub issuer: Issuer,
    /// The authorization code flow, behind its page.
    pub authorization: Arc<dyn AuthorizationFlow>,
    /// The device flow.
    pub device: Arc<dyn DeviceFlow>,
    /// The token and revocation endpoints' use case.
    pub tokens: Arc<dyn Tokens>,
    /// Introspection.
    pub introspection: Arc<dyn Introspection>,
    /// The people's use cases, behind the pages.
    pub people: Arc<dyn People>,
    /// The passkey ceremonies, behind the pages.
    pub passkeys: Arc<dyn Ceremonies>,
    /// A person's own passkeys, behind the account page.
    pub own_passkeys: Arc<dyn OwnPasskeys>,
    /// The relying party of the passkeys, whose origin alone may post to the pages.
    pub relying_party: RelyingParty,
    /// The proxies whose `X-Forwarded-For` names where a request came from.
    pub trusted_proxies: TrustedProxies,
    /// The signer whose public keys the JWKS serves.
    pub signer: Arc<dyn Signer>,
    /// What `/readyz` asks.
    pub readiness: Arc<dyn Readiness>,
    /// The time each request is answered at.
    pub clock: Clock,
    /// How many requests the provider's routes serve at once and how long one may take.
    pub bounds: Bounds,
}

/// Every route of the provider and every page, within `routes`' bounds, and the probes, outside
/// them, over `routes`. A page's route answers a request other than a GET only from the relying
/// party's origin.
pub fn router(routes: LoginRoutes) -> Router {
    let in_flight = Arc::new(InFlight::new(routes.bounds));
    let routes = Arc::new(routes);
    let provider = Router::new()
        .route(DISCOVERY_PATH, get(discovery::document))
        .route(JWKS_PATH, get(discovery::keys))
        .route(TOKEN_PATH, post(token::exchange))
        .route(DEVICE_AUTHORIZATION_PATH, post(device::start))
        .route(REVOCATION_PATH, post(token::revoke))
        .route(INTROSPECTION_PATH, post(introspection::introspect))
        .layer(DefaultBodyLimit::max(BODY_LIMIT));
    let pages = Router::new()
        .route("/", get(account::home))
        .route(
            AUTHORIZATION_PATH,
            get(authorization::show).post(authorization::decide),
        )
        .route(sign_in::SIGN_IN_PATH, get(sign_in::show))
        .route("/sign-in/recovery", post(sign_in::recover))
        .route("/sign-in/passkey/options", post(sign_in::begin_passkey))
        .route("/sign-in/passkey", post(sign_in::finish_passkey))
        .route("/sign-out", post(sign_in::sign_out))
        .route(
            INVITATION_PATH,
            get(invitation::show).post(invitation::accept),
        )
        .route(sign_in::ACCOUNT_PATH, get(account::show))
        .route("/account/passkeys/options", post(account::begin_passkey))
        .route("/account/passkeys", post(account::finish_passkey))
        .route("/account/passkeys/rename", post(account::rename_passkey))
        .route("/account/passkeys/delete", post(account::delete_passkey))
        .route(
            "/account/recovery-codes",
            post(account::replace_recovery_codes),
        )
        .route(
            DEVICE_VERIFICATION_PATH,
            get(verification::show).post(verification::decide),
        )
        .route(people::PEOPLE_PATH, get(people::show))
        .route("/people/invitations", post(people::invite))
        .route("/people/suspend", post(people::suspend))
        .route("/people/unsuspend", post(people::unsuspend))
        .route(pages::PASSKEY_SCRIPT_PATH, get(pages::passkey_script))
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&routes),
            pages::same_origin,
        ))
        .layer(DefaultBodyLimit::max(webauthn::RESPONSE_LIMIT));
    provider
        .merge(pages)
        .fallback(health::no_route)
        .layer(axum::middleware::from_fn_with_state(
            in_flight,
            bound::bound,
        ))
        .route("/healthz", get(health::live))
        .route("/readyz", get(health::ready))
        .with_state(routes)
}
