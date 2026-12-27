//! The provider's use cases: the device flow, the authorization code flow, the token endpoint and
//! introspection, all served by [`Provider`].

mod authorization_flow;
mod device_flow;
mod introspection;
mod tokens;

use std::sync::Arc;

use aws_lc_rs::constant_time::verify_slices_are_equal;

use crate::domain::people::attempt::AttemptLimit;
use crate::domain::provider::client::{ClientId, Clients};
use crate::domain::provider::issuer::{Audience, Issuer};
use crate::domain::provider::secret::SecretHash;
use crate::port::driven::provider::directory::Directory;
use crate::port::driven::provider::grant_store::GrantStore;
use crate::port::driven::provider::token_signing::TokenSigning;

/// How long what the provider issues stays valid, in seconds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Lifetimes {
    /// An access token.
    pub access_token: u32,
    /// A refresh token, from its issue; each rotation issues one valid this long again.
    pub refresh_token: u32,
    /// An authorization code (RFC 6749, section 4.1.2, recommends at most 10 minutes).
    pub authorization_code: u32,
    /// A device code and its user code.
    pub device_code: u32,
    /// The fewest seconds a client waits between two polls with a device code.
    pub poll_interval: u32,
}

impl Default for Lifetimes {
    /// An hour for an access token, 30 days for a refresh token, a minute for an authorization
    /// code, and RFC 8628's examples for the device flow: 10 minutes and 5 seconds.
    fn default() -> Self {
        Self {
            access_token: 3_600,
            refresh_token: 30 * 24 * 3_600,
            authorization_code: 60,
            device_code: 600,
            poll_interval: 5,
        }
    }
}

/// The confidential client that introspects: codehub's core, authenticating with its id and secret
/// (RFC 7662, section 2.1). The secret is kept only as its hash.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct IntrospectionClient {
    id: ClientId,
    secret: SecretHash,
}

impl IntrospectionClient {
    /// The client `id` authenticating with `secret`.
    #[must_use]
    pub fn new(id: ClientId, secret: &str) -> Self {
        Self {
            id,
            secret: SecretHash::of(secret),
        }
    }

    /// Whether `id` and `secret` are this client's. The secrets' hashes are compared in the same
    /// time wherever they differ.
    fn authenticates(&self, id: &str, secret: &str) -> bool {
        let secret_matches =
            verify_slices_are_equal(SecretHash::of(secret).as_bytes(), self.secret.as_bytes())
                .is_ok();
        secret_matches && id == self.id.as_str()
    }
}

/// What the provider is configured with.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProviderSettings {
    /// The issuer identifier, every token's `iss`.
    pub issuer: Issuer,
    /// codehub's one audience, every access token's `aud`.
    pub audience: Audience,
    /// The public clients served.
    pub clients: Clients,
    /// The client that introspects.
    pub introspection: IntrospectionClient,
    /// Where a person types a user code (RFC 8628, section 3.2).
    pub verification_uri: String,
    /// How long what is issued stays valid.
    pub lifetimes: Lifetimes,
    /// The device authorizations one source may start.
    pub device_starts: AttemptLimit,
}

/// 30 device authorizations from one source in 10 minutes, a device code's lifetime (issue #618).
pub const DEVICE_STARTS: AttemptLimit = AttemptLimit {
    max: 30,
    window: 10 * 60,
};

/// The OpenID Connect provider: it serves [`DeviceFlow`], [`AuthorizationFlow`], [`Tokens`] and
/// [`Introspection`] over a [`GrantStore`], signs its tokens through [`TokenSigning`],
/// and reads through [`Directory`] whether the person a token names is suspended and their name.
///
/// [`DeviceFlow`]: crate::port::driving::provider::device_flow::DeviceFlow
/// [`AuthorizationFlow`]: crate::port::driving::provider::authorization_flow::AuthorizationFlow
/// [`Tokens`]: crate::port::driving::provider::tokens::Tokens
/// [`Introspection`]: crate::port::driving::provider::introspection::Introspection
pub struct Provider {
    store: Arc<dyn GrantStore>,
    signing: Arc<dyn TokenSigning>,
    directory: Arc<dyn Directory>,
    settings: ProviderSettings,
}

impl Provider {
    /// The provider keeping its state in `store`, signing with `signing` and reading the people
    /// its grants name from `directory`, as `settings` say.
    #[must_use]
    pub fn new(
        store: Arc<dyn GrantStore>,
        signing: Arc<dyn TokenSigning>,
        directory: Arc<dyn Directory>,
        settings: ProviderSettings,
    ) -> Self {
        Self {
            store,
            signing,
            directory,
            settings,
        }
    }
}

/// `N` bytes from the system's random number generator, or `None` where it fails.
pub(crate) fn random<const N: usize>() -> Option<[u8; N]> {
    let mut bytes = [0_u8; N];
    aws_lc_rs::rand::fill(&mut bytes).ok()?;
    Some(bytes)
}

/// The Unix time `now`, in seconds, in milliseconds; a time before 1970 is 1970.
pub(crate) fn unix_millis(now: i64) -> u64 {
    u64::try_from(now).unwrap_or(0).saturating_mul(1_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_introspection_client_authenticates_only_with_its_id_and_secret() {
        let client = IntrospectionClient::new("codehub".parse().unwrap(), "s3cret");

        assert!(client.authenticates("codehub", "s3cret"));
        assert!(!client.authenticates("codehub", "s3cres"));
        assert!(!client.authenticates("other", "s3cret"));
    }
}
