//! Limits on attempts to guess a code, and on requests that keep something for a client not
//! signed in.

use std::fmt;
use std::net::{IpAddr, Ipv6Addr};

use crate::domain::provider::id::Subject;

/// Where a request not signed in comes from, as the limits count it: the client's address, an IPv6
/// address taken as its /64, since one host is handed a /64 and picks any address in it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct RequestSource(IpAddr);

impl RequestSource {
    /// The source of a request that came from `peer`, where `forwarded` are the addresses the
    /// proxies in front of the module reported, the nearest proxy's last, as `X-Forwarded-For`
    /// lists them. An address is taken from `forwarded` only while the hop that reported it is
    /// `trusted`, so a client that writes the header itself names no source but its own. An IPv4
    /// address written as IPv6, as a socket listening on `[::]` reports one, is asked of `trusted`
    /// as IPv4.
    #[must_use]
    pub fn of(peer: IpAddr, forwarded: &[IpAddr], trusted: impl Fn(IpAddr) -> bool) -> Self {
        let mut client = peer.to_canonical();
        for hop in forwarded.iter().rev() {
            if !trusted(client) {
                break;
            }
            client = hop.to_canonical();
        }
        Self::from(client)
    }
}

impl From<IpAddr> for RequestSource {
    /// The source of a client at `address`, an IPv4 address written as IPv6 taken as IPv4.
    fn from(address: IpAddr) -> Self {
        let address = address.to_canonical();
        Self(match address {
            IpAddr::V4(_) => address,
            IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() & !u128::from(u64::MAX))),
        })
    }
}

impl fmt::Display for RequestSource {
    /// An IPv4 address as it is, an IPv6 one as its /64.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            IpAddr::V4(v4) => write!(formatter, "{v4}"),
            IpAddr::V6(v6) => write!(formatter, "{v6}/64"),
        }
    }
}

/// What one limit counts: attempts of one kind by one source.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct AttemptKey(String);

impl AttemptKey {
    /// Attempts to sign in with a recovery code from `source`: whoever tries a code is not known
    /// until it matches.
    #[must_use]
    pub fn recovery(source: RequestSource) -> Self {
        Self(format!("recovery:{source}"))
    }

    /// Attempts by the person named `subject` to decide a device authorization by its user code
    /// (RFC 8628, section 5.1).
    #[must_use]
    pub fn user_code(subject: &Subject) -> Self {
        Self(format!("user-code:{subject}"))
    }

    /// Device authorizations started from `source` (issue #618).
    #[must_use]
    pub fn device_authorization(source: RequestSource) -> Self {
        Self(format!("device-authorization:{source}"))
    }

    /// Passkey sign-ins started from `source` (issue #618).
    #[must_use]
    pub fn passkey_sign_in(source: RequestSource) -> Self {
        Self(format!("passkey-sign-in:{source}"))
    }

    /// The key as the store keeps it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// At most `max` attempts within the last `window` seconds. At guessing a code a success is not
/// counted, and the failures before it stay counted; a request that keeps something is counted
/// whatever comes of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AttemptLimit {
    /// The most attempts admitted within the window.
    pub max: u32,
    /// The window, in seconds.
    pub window: u32,
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::{AttemptKey, RequestSource};

    fn ip(address: &str) -> IpAddr {
        address.parse().unwrap()
    }

    /// The proxy at 10.0.0.9 is trusted, no other address is.
    fn trusted(address: IpAddr) -> bool {
        address == ip("10.0.0.9")
    }

    #[test]
    fn a_trusted_proxy_names_the_client_and_an_untrusted_one_names_itself() {
        let client = ip("203.0.113.7");
        assert_eq!(
            RequestSource::of(ip("10.0.0.9"), &[client], trusted),
            RequestSource::from(client)
        );
        // The control: the same header from a peer nobody trusts names the peer.
        assert_eq!(
            RequestSource::of(ip("198.51.100.1"), &[client], trusted),
            RequestSource::from(ip("198.51.100.1"))
        );
    }

    #[test]
    fn a_trusted_proxys_ipv4_address_written_as_ipv6_is_still_trusted() {
        // A socket listening on `[::]` reports the IPv4 proxy 10.0.0.9 as `::ffff:10.0.0.9`.
        let client = ip("203.0.113.7");
        assert_eq!(
            RequestSource::of(ip("::ffff:10.0.0.9"), &[client], trusted),
            RequestSource::from(client)
        );
    }

    #[test]
    fn a_hop_is_taken_only_while_the_one_that_reported_it_is_trusted() {
        // 10.0.0.9 reported 198.51.100.1, which nobody trusts, so what it reported is its own.
        let forwarded = [ip("203.0.113.7"), ip("198.51.100.1")];
        assert_eq!(
            RequestSource::of(ip("10.0.0.9"), &forwarded, trusted),
            RequestSource::from(ip("198.51.100.1"))
        );
        // A chain of trusted proxies is followed to the client.
        let chain = [ip("203.0.113.7"), ip("10.0.0.9")];
        assert_eq!(
            RequestSource::of(ip("10.0.0.9"), &chain, trusted),
            RequestSource::from(ip("203.0.113.7"))
        );
        // A trusted peer that reported nothing is the source.
        assert_eq!(
            RequestSource::of(ip("10.0.0.9"), &[], trusted),
            RequestSource::from(ip("10.0.0.9"))
        );
    }

    #[test]
    fn what_one_source_does_of_each_kind_is_counted_apart() {
        let source = RequestSource::from(ip("198.51.100.1"));
        let recovery = AttemptKey::recovery(source);
        let device = AttemptKey::device_authorization(source);
        let passkey = AttemptKey::passkey_sign_in(source);
        assert!(recovery != device && device != passkey && passkey != recovery);
    }

    #[test]
    fn an_ipv6_source_is_its_64_and_an_ipv4_one_is_itself() {
        let one = RequestSource::from(ip("2001:db8:1:2::1"));
        assert_eq!(one, RequestSource::from(ip("2001:db8:1:2:ffff::9")));
        assert_eq!(one.to_string(), "2001:db8:1:2::/64");
        // The control: the next /64 is another source.
        assert_ne!(one, RequestSource::from(ip("2001:db8:1:3::1")));
        assert_ne!(
            RequestSource::from(ip("10.0.0.1")),
            RequestSource::from(ip("10.0.0.2"))
        );
        assert_eq!(
            RequestSource::from(ip("::ffff:10.0.0.1")),
            RequestSource::from(ip("10.0.0.1"))
        );
    }
}
