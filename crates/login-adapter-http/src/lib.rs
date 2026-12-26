//! The login module's OpenID Connect provider over HTTP (ADR 0108, step 1): discovery and the JWKS,
//! the device authorization and token endpoints, introspection, and the probes, on the `login`
//! role's own listening address.

mod bound;
mod device;
mod discovery;
mod form;
mod health;
mod introspection;
mod token;

use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post};
use bound::InFlight;
use jwt_signer::Signer;
use login::domain::provider::issuer::Issuer;
use login::port::driving::provider::device_flow::DeviceFlow;
use login::port::driving::provider::introspection::Introspection;
use login::port::driving::provider::tokens::Tokens;

pub use bound::Bounds;
pub use health::{NotReady, Readiness};

/// Where the discovery document is (OpenID Connect Discovery 1.0, section 4).
pub const DISCOVERY_PATH: &str = "/.well-known/openid-configuration";

/// Where the public keys are, as the core publishes its own (ADR 0068).
pub const JWKS_PATH: &str = "/.well-known/jwks.json";

/// The token endpoint (RFC 6749, section 3.2).
pub const TOKEN_PATH: &str = "/oauth/token";

/// The device authorization endpoint (RFC 8628, section 3.1).
pub const DEVICE_AUTHORIZATION_PATH: &str = "/oauth/device_authorization";

/// The introspection endpoint (RFC 7662, section 2).
pub const INTROSPECTION_PATH: &str = "/oauth/introspect";

/// Where a person types a user code, the device authorization's `verification_uri`. The page that
/// answers there comes with signing a person in (issue #470, step 2).
pub const DEVICE_VERIFICATION_PATH: &str = "/device";

/// The largest request body read: every request here is a short form.
const BODY_LIMIT: usize = 16 * 1024;

/// The current Unix time, in seconds, which the composition site supplies.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// What the routes are served from.
pub struct LoginRoutes {
    /// The issuer identifier, under which every endpoint is.
    pub issuer: Issuer,
    /// The device flow.
    pub device: Arc<dyn DeviceFlow>,
    /// The token endpoint's use case.
    pub tokens: Arc<dyn Tokens>,
    /// Introspection.
    pub introspection: Arc<dyn Introspection>,
    /// The signer whose public keys the JWKS serves.
    pub signer: Arc<dyn Signer>,
    /// What `/readyz` asks.
    pub readiness: Arc<dyn Readiness>,
    /// The time each request is answered at.
    pub clock: Clock,
    /// How many requests the provider's routes serve at once and how long one may take.
    pub bounds: Bounds,
}

/// Every route of the provider, within `routes`' bounds, and the probes, outside them, over
/// `routes`.
pub fn router(routes: LoginRoutes) -> Router {
    let in_flight = Arc::new(InFlight::new(routes.bounds));
    Router::new()
        .route(DISCOVERY_PATH, get(discovery::document))
        .route(JWKS_PATH, get(discovery::keys))
        .route(TOKEN_PATH, post(token::exchange))
        .route(DEVICE_AUTHORIZATION_PATH, post(device::start))
        .route(INTROSPECTION_PATH, post(introspection::introspect))
        .fallback(health::no_route)
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(axum::middleware::from_fn_with_state(
            in_flight,
            bound::bound,
        ))
        .route("/healthz", get(health::live))
        .route("/readyz", get(health::ready))
        .with_state(Arc::new(routes))
}
