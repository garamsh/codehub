//! The provider's routes and the pages over in-memory adapters, and a client calling them in
//! process from a peer at [`PEER`].

use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jwt_signer::{JwkSet, Signer, SigningError};
use login::domain::passkey::relying_party::RelyingParty;
use login::domain::people::person::Person;
use login::domain::people::recovery_code::hash_presented;
use login::domain::provider::client::{Client, Clients};
use login::domain::provider::id::{ID_RANDOM_BYTES, Subject};
use login::port::driven::people::people_store::PeopleStore;
use login::use_case::passkey::{PasskeySettings, Passkeys};
use login::use_case::people::{Accounts, PeopleSettings};
use login::use_case::provider::{
    DEVICE_STARTS, IntrospectionClient, Lifetimes, Provider, ProviderSettings,
};
use login_adapter_http::{Bounds, LoginRoutes, NotReady, Readiness, TrustedProxies, router};
use login_adapter_memory::{
    MemoryGrantStore, MemoryPasskeyStore, MemoryPeopleStore, RecordingTokenSigning,
};
use serde_json::{Value, json};
use tower::ServiceExt as _;

/// The issuer of every test's provider.
pub const ISSUER: &str = "https://login.example.com";

/// The id and secret of the introspecting client.
pub const INTROSPECTION: (&str, &str) = ("codehub-core", "introspection-secret");

/// The redirect URI `codehub-web` registered.
pub const REDIRECT_URI: &str = "https://app.example.com/callback";

/// The one it registered on this machine.
pub const LOOPBACK_URI: &str = "http://[::1]:8400/callback?from=login";

/// The Unix time every test starts at.
pub const NOW: i64 = 1_800_000_000;

/// The address every request comes from.
pub const PEER: &str = "192.0.2.7:40000";

/// The recovery code of the admin every harness holds.
pub const ADMIN_CODE: &str = "ADM1-ADM1-ADM1-ADM1";

/// The admin's subject.
///
/// # Panics
///
/// Never.
#[cfg(test)]
pub fn admin() -> Subject {
    Subject::new_v7(1_766_000_000_000, [9; ID_RANDOM_BYTES])
}

/// A signer whose key set is one fixed key; the provider's tokens are signed by the recording
/// signer instead.
pub struct OneKey;

#[async_trait::async_trait]
impl Signer for OneKey {
    async fn sign(&self, _typ: &str, _claims: &Value) -> Result<String, SigningError> {
        Err(SigningError::new("this signer signs nothing"))
    }

    async fn public_keys(&self) -> Result<JwkSet, SigningError> {
        serde_json::from_value(json!({ "keys": [{
            "kid": "k-1", "alg": "ES256", "use": "sig", "kty": "EC", "crv": "P-256", "x": "eA", "y": "eQ"
        }] }))
        .map_err(|error| SigningError::new(error.to_string()))
    }
}

/// A signer whose keys never come, which says when they are first asked for.
#[derive(Default)]
pub struct Stalled {
    /// Notified when the keys are asked for.
    pub asked: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl Signer for Stalled {
    async fn sign(&self, _typ: &str, _claims: &Value) -> Result<String, SigningError> {
        Err(SigningError::new("this signer signs nothing"))
    }

    async fn public_keys(&self) -> Result<JwkSet, SigningError> {
        self.asked.notify_one();
        std::future::pending().await
    }
}

/// A readiness probe whose answer the test sets.
#[derive(Default)]
pub struct Settable(pub Mutex<Option<NotReady>>);

#[async_trait::async_trait]
impl Readiness for Settable {
    async fn check(&self) -> Result<(), NotReady> {
        let answer = *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        answer.map_or(Ok(()), Err)
    }
}

/// The routes, the provider behind them, the probe and the clock they read.
pub struct Harness {
    /// The routes.
    pub router: Router,
    /// The provider, for what no route does: a person's decision, without a session.
    pub provider: Arc<Provider>,
    /// The signer, to read what it signed.
    pub signing: Arc<RecordingTokenSigning>,
    /// The people store, to read what it keeps.
    pub people: Arc<MemoryPeopleStore>,
    /// The readiness probe.
    pub readiness: Arc<Settable>,
    /// The time the routes answer at.
    pub now: Arc<AtomicI64>,
}

/// Bounds no test reaches.
pub const UNREACHED: Bounds = Bounds {
    max_in_flight: NonZeroUsize::MIN.saturating_add(63),
    request_timeout: Duration::from_secs(60),
};

/// A provider serving `ch` (the device grant) behind the routes, at [`NOW`].
#[cfg(test)]
pub fn harness() -> Harness {
    harness_over(Arc::new(OneKey), UNREACHED)
}

/// [`harness`], with `trusted` the proxies whose `X-Forwarded-For` is read.
#[cfg(test)]
pub fn harness_trusting(trusted: TrustedProxies) -> Harness {
    harness_of(Arc::new(OneKey), UNREACHED, trusted)
}

/// A provider serving `ch` (the device grant) behind the routes within `bounds`, with `signer`'s
/// keys at the JWKS, at [`NOW`].
///
/// # Panics
///
/// Never: every value it parses is valid.
#[cfg(test)]
pub fn harness_over(signer: Arc<dyn Signer>, bounds: Bounds) -> Harness {
    harness_of(signer, bounds, TrustedProxies::default())
}

/// The routes over in-memory adapters holding one admin, [`admin`], who signs in with
/// [`ADMIN_CODE`], with `signer`'s keys at the JWKS, within `bounds`, trusting `trusted`.
///
/// # Panics
///
/// Never: every value it parses is valid.
#[cfg(test)]
pub fn harness_of(signer: Arc<dyn Signer>, bounds: Bounds, trusted: TrustedProxies) -> Harness {
    let settings = ProviderSettings {
        issuer: ISSUER.parse().unwrap(),
        audience: "codehub".parse().unwrap(),
        clients: Clients::new(vec![
            Client::new("ch".parse().unwrap(), Vec::new(), true),
            Client::new(
                "codehub-web".parse().unwrap(),
                vec![REDIRECT_URI.parse().unwrap(), LOOPBACK_URI.parse().unwrap()],
                false,
            ),
        ])
        .unwrap(),
        introspection: IntrospectionClient::new(INTROSPECTION.0.parse().unwrap(), INTROSPECTION.1),
        verification_uri: format!("{ISSUER}/device"),
        lifetimes: Lifetimes::default(),
        device_starts: DEVICE_STARTS,
    };
    let grants = Arc::new(MemoryGrantStore::new());
    let people = Arc::new(MemoryPeopleStore::new(grants.clone()));
    people.put_person(Person {
        subject: admin(),
        name: "Admin".parse().unwrap(),
        admin: true,
        suspended: false,
        created_at: NOW,
    });
    give_admin_code(&people);
    let signing = Arc::new(RecordingTokenSigning::new());
    let provider = Arc::new(Provider::new(
        grants,
        signing.clone(),
        people.clone(),
        settings,
    ));
    let relying_party = RelyingParty::of_issuer(&ISSUER.parse().unwrap()).unwrap();
    let accounts = Arc::new(Accounts::new(
        people.clone(),
        provider.clone(),
        PeopleSettings::default(),
    ));
    let passkeys = Arc::new(Passkeys::new(
        Arc::new(MemoryPasskeyStore::new(people.clone())),
        people.clone(),
        PasskeySettings::new(relying_party.clone()),
    ));
    let readiness = Arc::new(Settable::default());
    let now = Arc::new(AtomicI64::new(NOW));
    let clock_now = now.clone();
    let router = router(LoginRoutes {
        issuer: ISSUER.parse().unwrap(),
        authorization: provider.clone(),
        device: provider.clone(),
        tokens: provider.clone(),
        introspection: provider.clone(),
        people: accounts,
        passkeys: passkeys.clone(),
        own_passkeys: passkeys,
        relying_party,
        trusted_proxies: trusted,
        signer,
        readiness: readiness.clone(),
        clock: Arc::new(move || clock_now.load(Ordering::SeqCst)),
        bounds,
    })
    .layer(MockConnectInfo(PEER.parse::<SocketAddr>().unwrap()));
    Harness {
        router,
        provider,
        signing,
        people,
        readiness,
        now,
    }
}

/// An answer: its status, headers and body, the body as JSON where it is.
pub struct Answer {
    /// The status.
    pub status: StatusCode,
    /// The headers.
    pub headers: HeaderMap,
    /// The body as text.
    pub text: String,
}

impl Answer {
    /// The body as JSON.
    ///
    /// # Panics
    ///
    /// Where the body is not JSON.
    #[cfg(test)]
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap()
    }
}

/// Sends `request` to `router`.
///
/// # Panics
///
/// Where the body cannot be read.
#[cfg(test)]
pub async fn send(router: &Router, request: Request<Body>) -> Answer {
    let answer = router.clone().oneshot(request).await.unwrap();
    let status = answer.status();
    let headers = answer.headers().clone();
    let bytes = to_bytes(answer.into_body(), 1 << 20).await.unwrap();
    Answer {
        status,
        headers,
        text: String::from_utf8(bytes.to_vec()).unwrap(),
    }
}

/// A GET of `path`.
///
/// # Panics
///
/// Never: the request is well formed.
#[cfg(test)]
pub fn get(path: &str) -> Request<Body> {
    Request::get(path).body(Body::empty()).unwrap()
}

/// A POST of the form `form` to `path`, with `authorization` as the header where given.
///
/// # Panics
///
/// Never: the request is well formed.
#[cfg(test)]
pub fn post(path: &str, form: &str, authorization: Option<&str>) -> Request<Body> {
    let mut request =
        Request::post(path).header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    if let Some(authorization) = authorization {
        request = request.header(header::AUTHORIZATION, authorization);
    }
    request.body(Body::from(form.to_owned())).unwrap()
}

/// The Basic header of `id` and `secret`.
#[cfg(test)]
pub fn basic(id: &str, secret: &str) -> String {
    format!("Basic {}", STANDARD.encode(format!("{id}:{secret}")))
}

/// Gives the admin [`ADMIN_CODE`] as their one recovery code.
///
/// # Panics
///
/// Where the in-memory store waits or fails, which it does not.
#[cfg(test)]
pub fn give_admin_code(people: &MemoryPeopleStore) {
    let (subject, codes) = (admin(), [hash_presented(ADMIN_CODE)]);
    let replacing = people.replace_recovery_codes(&subject, &codes);
    let mut replacing = std::pin::pin!(replacing);
    let polled = replacing
        .as_mut()
        .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
    let std::task::Poll::Ready(replaced) = polled else {
        panic!("the in-memory store waited");
    };
    replaced.unwrap();
}
