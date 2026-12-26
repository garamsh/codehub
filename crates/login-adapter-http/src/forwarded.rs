//! Where a request came from: the peer's address, and what the proxies in front of the module
//! reported in `X-Forwarded-For`, taken only from the proxies the operator trusts (issue #470,
//! lead decision of 2026-12-26 15:42Z).

use std::fmt;
use std::net::IpAddr;
use std::str::FromStr;

use axum::http::HeaderMap;
use login::domain::people::attempt::RecoverySource;

/// The header a proxy appends the address it was reached from to.
const X_FORWARDED_FOR: &str = "x-forwarded-for";

/// The addresses of the proxies whose `X-Forwarded-For` is read. None trusts no proxy, so every
/// request is taken to come from its peer.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct TrustedProxies(Vec<ProxyRange>);

impl TrustedProxies {
    /// The proxies in `ranges`.
    #[must_use]
    pub const fn new(ranges: Vec<ProxyRange>) -> Self {
        Self(ranges)
    }

    /// Whether `address` is a trusted proxy's.
    fn trust(&self, address: IpAddr) -> bool {
        self.0.iter().any(|range| range.holds(address))
    }

    /// Where a request from `peer` with `headers` counts as coming from.
    pub(crate) fn source(&self, peer: IpAddr, headers: &HeaderMap) -> RecoverySource {
        RecoverySource::of(peer, &forwarded(headers), |address| self.trust(address))
    }
}

/// The addresses `X-Forwarded-For` lists, its lines joined in the order they came, from the right
/// up to the first entry that is not an address, which a client may have written to hide its own
/// behind it; a line that is not text ends them in the same way.
fn forwarded(headers: &HeaderMap) -> Vec<IpAddr> {
    let mut entries = Vec::new();
    for line in headers.get_all(X_FORWARDED_FOR) {
        match line.to_str() {
            Ok(line) => entries.extend(line.split(',').map(|entry| entry.trim().parse().ok())),
            Err(_) => entries.push(None),
        }
    }
    let mut readable: Vec<IpAddr> = entries.into_iter().rev().map_while(|entry| entry).collect();
    readable.reverse();
    readable
}

/// An address, or a block of addresses written `address/prefix`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ProxyRange {
    network: IpAddr,
    prefix: u8,
}

/// Why a proxy range was refused.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct InvalidProxyRange(String);

impl fmt::Display for InvalidProxyRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is neither an IP address nor one with a prefix length (`10.0.0.0/8`) whose bits after the prefix are 0",
            self.0
        )
    }
}

impl std::error::Error for InvalidProxyRange {}

impl FromStr for ProxyRange {
    type Err = InvalidProxyRange;

    /// An IPv4 or IPv6 address, with `/` and a prefix length up to 32 or 128. An IPv4 address
    /// written as IPv6 is taken as IPv4, as [`RecoverySource::of`] asks of it.
    fn from_str(written: &str) -> Result<Self, Self::Err> {
        let invalid = || InvalidProxyRange(written.to_owned());
        let (address, prefix) = match written.split_once('/') {
            Some((address, prefix)) => (address, Some(prefix)),
            None => (written, None),
        };
        let address: IpAddr = address.parse().map_err(|_| invalid())?;
        let bits = match address {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        };
        let prefix = match prefix {
            // Only digits: `u8::from_str` also takes a leading `+`.
            Some(prefix)
                if !prefix.is_empty() && prefix.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                prefix.parse::<u8>().map_err(|_| invalid())?
            }
            Some(_) => return Err(invalid()),
            None => bits,
        };
        if prefix > bits {
            return Err(invalid());
        }
        let range = canonical(Self {
            network: address,
            prefix,
        });
        if range.mask(range.network) == range.network {
            Ok(range)
        } else {
            Err(invalid())
        }
    }
}

/// `range` with an IPv4 address written as IPv6 (`::ffff:a.b.c.d/p`, `p` at least 96) taken as
/// IPv4.
fn canonical(range: ProxyRange) -> ProxyRange {
    match range.network {
        IpAddr::V6(v6) if range.prefix >= 96 => {
            v6.to_ipv4_mapped().map_or(range, |v4| ProxyRange {
                network: IpAddr::V4(v4),
                prefix: range.prefix - 96,
            })
        }
        IpAddr::V6(_) | IpAddr::V4(_) => range,
    }
}

impl ProxyRange {
    /// `address` with the bits after the prefix cleared, where it is of the range's family.
    fn mask(self, address: IpAddr) -> IpAddr {
        match address {
            IpAddr::V4(v4) => {
                let kept = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                IpAddr::V4((v4.to_bits() & kept).into())
            }
            IpAddr::V6(v6) => {
                let kept = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                IpAddr::V6((v6.to_bits() & kept).into())
            }
        }
    }

    /// Whether `address`, an IPv4 address written as IPv6 taken as IPv4, is in the range.
    fn holds(self, address: IpAddr) -> bool {
        let address = address.to_canonical();
        address.is_ipv4() == self.network.is_ipv4() && self.mask(address) == self.network
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(lines: &[&'static str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for line in lines {
            headers.append(X_FORWARDED_FOR, HeaderValue::from_static(line));
        }
        headers
    }

    fn addresses(written: &[&str]) -> Vec<IpAddr> {
        written
            .iter()
            .map(|address| address.parse().unwrap())
            .collect()
    }

    #[test]
    fn joins_the_lines_in_the_order_they_came() {
        assert_eq!(
            forwarded(&headers(&["198.51.100.1, 203.0.113.9", "2001:db8::1"])),
            addresses(&["198.51.100.1", "203.0.113.9", "2001:db8::1"])
        );
    }

    #[test]
    fn stops_at_the_first_entry_from_the_right_that_is_no_address() {
        for (line, kept) in [
            ("198.51.100.1, unknown, 203.0.113.9", &["203.0.113.9"][..]),
            (
                "198.51.100.1, 203.0.113.9:443, 203.0.113.10",
                &["203.0.113.10"][..],
            ),
            (
                "198.51.100.1, [2001:db8::1], 203.0.113.9",
                &["203.0.113.9"][..],
            ),
            ("198.51.100.1,, 203.0.113.9", &["203.0.113.9"][..]),
            ("198.51.100.1, 203.0.113.9, _hidden", &[][..]),
        ] {
            assert_eq!(forwarded(&headers(&[line])), addresses(kept), "{line}");
        }
        assert_eq!(
            forwarded(&headers(&["198.51.100.1, unknown", "203.0.113.9"])),
            addresses(&["203.0.113.9"])
        );
    }

    #[test]
    fn a_line_that_is_not_text_ends_the_addresses_there() {
        let mut headers = headers(&["198.51.100.1"]);
        headers.append(X_FORWARDED_FOR, HeaderValue::from_bytes(b"\xff").unwrap());
        headers.append(X_FORWARDED_FOR, HeaderValue::from_static("203.0.113.9"));
        assert_eq!(forwarded(&headers), addresses(&["203.0.113.9"]));
    }

    #[test]
    fn a_range_holds_the_addresses_under_its_prefix_alone() {
        let range: ProxyRange = "10.1.0.0/16".parse().unwrap();
        assert!(range.holds("10.1.200.3".parse().unwrap()));
        assert!(range.holds("::ffff:10.1.0.1".parse().unwrap()));
        assert!(!range.holds("10.2.0.1".parse().unwrap()));
        assert!(!range.holds("::a01:1".parse().unwrap()));
        let one: ProxyRange = "2001:db8::9".parse().unwrap();
        assert!(one.holds("2001:db8::9".parse().unwrap()));
        assert!(!one.holds("2001:db8::8".parse().unwrap()));
        let every: ProxyRange = "0.0.0.0/0".parse().unwrap();
        assert!(every.holds("203.0.113.9".parse().unwrap()));
        assert!(!every.holds("2001:db8::9".parse().unwrap()));
        let mapped: ProxyRange = "::ffff:10.0.0.0/104".parse().unwrap();
        assert_eq!(mapped, "10.0.0.0/8".parse().unwrap());
    }

    #[test]
    fn refuses_a_range_with_bits_past_its_prefix_or_no_address() {
        for refused in [
            "10.0.0.1/8",
            "10.0.0.0/33",
            "2001:db8::/129",
            "10.0.0.0/",
            "10.0.0.0/+8",
            "10.0.0.0/ 8",
            "proxy.example",
            "",
        ] {
            assert!(refused.parse::<ProxyRange>().is_err(), "{refused}");
        }
    }

    #[test]
    fn a_source_is_read_through_trusted_proxies_alone() {
        let trusted = TrustedProxies::new(vec!["192.0.2.0/24".parse().unwrap()]);
        let line = headers(&["198.51.100.1, 192.0.2.8"]);
        assert_eq!(
            trusted.source("192.0.2.7".parse().unwrap(), &line),
            RecoverySource::from("198.51.100.1".parse::<IpAddr>().unwrap())
        );
        assert_eq!(
            TrustedProxies::default().source("192.0.2.7".parse().unwrap(), &line),
            RecoverySource::from("192.0.2.7".parse::<IpAddr>().unwrap())
        );
    }
}
