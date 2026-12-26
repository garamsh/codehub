//! The relying party a passkey is scoped to: the RP ID and the one origin its pages are served
//! from.

use std::fmt;

use aws_lc_rs::digest::{SHA256, digest};

use crate::domain::provider::issuer::Issuer;

/// The RP ID and origin every ceremony is checked against, each compared for exact equality
/// (issue #470, lead decision of 2026-12-26).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RelyingParty {
    id: String,
    origin: String,
}

/// Why an issuer gives no relying party.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InvalidRelyingParty {
    /// The issuer's host is an IP address or carries user information, and an RP ID is a domain
    /// (WebAuthn Level 3, section 5.1.3, step 8).
    NotADomain,
}

impl fmt::Display for InvalidRelyingParty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotADomain => f.write_str(
                "the issuer's host is no domain, so it can be no relying party's id for passkeys",
            ),
        }
    }
}

impl std::error::Error for InvalidRelyingParty {}

impl RelyingParty {
    /// The relying party of the login module's issuer (issue #470, lead decision of 2026-12-26):
    /// its origin is the issuer's scheme, host and port, where its pages are served, without the
    /// default port and the issuer's path, and its RP ID the issuer's host, in lower case.
    ///
    /// # Errors
    ///
    /// [`InvalidRelyingParty::NotADomain`] where the host is an IP address or carries user
    /// information.
    pub fn of_issuer(issuer: &Issuer) -> Result<Self, InvalidRelyingParty> {
        let rest = issuer
            .as_str()
            .strip_prefix("https://")
            .unwrap_or(issuer.as_str());
        let authority = rest.split('/').next().unwrap_or(rest).to_ascii_lowercase();
        let authority = authority
            .strip_suffix(":443")
            .map_or(authority.clone(), str::to_owned);
        let host = authority
            .rsplit_once(':')
            .map_or(authority.as_str(), |(host, _)| host);
        let is_ipv4 = host
            .split('.')
            .all(|label| !label.is_empty() && label.bytes().all(|byte| byte.is_ascii_digit()));
        if authority.contains('@') || host.starts_with('[') || host.is_empty() || is_ipv4 {
            return Err(InvalidRelyingParty::NotADomain);
        }
        Ok(Self {
            id: host.to_owned(),
            origin: format!("https://{authority}"),
        })
    }

    /// The relying party of `id` and `origin` as given, for a test vector recorded elsewhere.
    #[cfg(test)]
    pub(crate) fn new(id: &str, origin: &str) -> Self {
        Self {
            id: id.to_owned(),
            origin: origin.to_owned(),
        }
    }

    /// The RP ID.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The origin.
    #[must_use]
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The SHA-256 of the RP ID, which authenticator data carries.
    #[must_use]
    pub fn id_hash(&self) -> [u8; 32] {
        let mut hash = [0_u8; 32];
        hash.copy_from_slice(digest(&SHA256, self.id.as_bytes()).as_ref());
        hash
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(issuer: &str) -> Result<RelyingParty, InvalidRelyingParty> {
        RelyingParty::of_issuer(&issuer.parse().unwrap())
    }

    #[test]
    fn the_issuers_host_is_the_rp_id_and_its_origin_the_pages_origin() {
        let party = of("https://Login.Example.com/oidc").unwrap();
        assert_eq!(party.id(), "login.example.com");
        assert_eq!(party.origin(), "https://login.example.com");

        let with_port = of("https://login.example.com:8443").unwrap();
        assert_eq!(with_port.id(), "login.example.com");
        assert_eq!(with_port.origin(), "https://login.example.com:8443");

        // An origin is serialised without its scheme's default port.
        let default_port = of("https://login.example.com:443/oidc").unwrap();
        assert_eq!(default_port.origin(), "https://login.example.com");
    }

    #[test]
    fn an_ip_address_or_user_information_gives_no_relying_party() {
        assert!(of("https://login.example.com").is_ok());
        assert_eq!(
            of("https://192.0.2.1"),
            Err(InvalidRelyingParty::NotADomain)
        );
        assert_eq!(
            of("https://[2001:db8::1]:8443"),
            Err(InvalidRelyingParty::NotADomain)
        );
        assert_eq!(
            of("https://user@login.example.com"),
            Err(InvalidRelyingParty::NotADomain)
        );
    }
}
