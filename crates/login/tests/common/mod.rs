//! The provider wired to in-memory adapters, and the values the tests share.

use std::sync::Arc;

use login::domain::provider::client::{Client, Clients};
use login::domain::provider::id::{ID_RANDOM_BYTES, Subject};
use login::use_case::provider::{IntrospectionClient, Lifetimes, Provider, ProviderSettings};
use login_adapter_memory::{MemoryGrantStore, RecordingAccessTokenSigning};

/// The issuer every test's provider is.
pub const ISSUER: &str = "https://login.example.com";

/// codehub's audience in every test.
pub const AUDIENCE: &str = "codehub";

/// The redirect URI the web clients registered.
pub const REDIRECT_URI: &str = "https://app.example.com/callback";

/// The id and secret of the introspecting client.
pub const INTROSPECTION: (&str, &str) = ("codehub-core", "introspection-secret");

/// The code verifier of RFC 7636, appendix B.
pub const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";

/// The `S256` challenge of [`VERIFIER`].
pub const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

/// The Unix time the tests start at.
pub const NOW: i64 = 1_800_000_000;

/// A provider over in-memory adapters, and the signer, to read what it signed.
pub struct Harness {
    /// The provider.
    pub provider: Provider,
    /// The signer it signs with.
    pub signing: Arc<RecordingAccessTokenSigning>,
}

/// A client from its id, its redirect URIs and whether it takes the device grant.
#[cfg(test)]
fn client(id: &str, redirect_uris: &[&str], device_grant: bool) -> Client {
    Client::new(
        id.parse().unwrap(),
        redirect_uris
            .iter()
            .map(|uri| uri.parse().unwrap())
            .collect(),
        device_grant,
    )
}

/// The settings of a provider serving `ch` and `desktop` (the device grant), and `web` and
/// `other-web` (the authorization code grant, both registered at [`REDIRECT_URI`]), with the
/// default lifetimes.
///
/// # Panics
///
/// Never: every value it parses is valid.
#[cfg(test)]
pub fn settings() -> ProviderSettings {
    ProviderSettings {
        issuer: ISSUER.parse().unwrap(),
        audience: AUDIENCE.parse().unwrap(),
        clients: Clients::new(vec![
            client("ch", &[], true),
            client("desktop", &[], true),
            client("web", &[REDIRECT_URI], false),
            client("other-web", &[REDIRECT_URI], false),
        ])
        .unwrap(),
        introspection: IntrospectionClient::new(INTROSPECTION.0.parse().unwrap(), INTROSPECTION.1),
        verification_uri: format!("{ISSUER}/device"),
        lifetimes: Lifetimes::default(),
    }
}

/// A provider with [`settings`] over in-memory adapters.
#[cfg(test)]
pub fn harness() -> Harness {
    let signing = Arc::new(RecordingAccessTokenSigning::new());
    Harness {
        provider: Provider::new(
            Arc::new(MemoryGrantStore::new()),
            signing.clone(),
            settings(),
        ),
        signing,
    }
}

/// A subject drawn from `seed`.
#[cfg(test)]
pub fn subject(seed: u8) -> Subject {
    Subject::new_v7(1_766_000_000_000, [seed; ID_RANDOM_BYTES])
}
