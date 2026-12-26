//! A SPIFFE ID: the identity an X.509-SVID presented over mTLS names, linked to a principal like
//! the issuer and subject of a token (ADR 0091, ADR 0093).

use std::fmt;
use std::str::FromStr;

use super::principal::Identity;

/// What a SPIFFE ID begins with.
const SCHEME: &str = "spiffe://";

/// The longest SPIFFE ID accepted, in bytes: the length the SPIFFE ID specification asks every
/// implementation to support (SPIFFE-ID §2.3).
const MAX_LENGTH: usize = 2048;

/// A SPIFFE ID, `spiffe://<trust domain><path>`, as the SPIFFE ID specification (§2) writes it: a
/// trust domain of lowercase letters, digits, `.`, `-` and `_`, and a path of segments of letters,
/// digits, `.`, `-` and `_`, none of them `.` or `..`, and no trailing `/`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct SpiffeId {
    /// The identity it is linked as, whose subject is the whole SPIFFE ID.
    identity: Identity,
}

/// Why text is not a SPIFFE ID.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InvalidSpiffeId {
    /// It does not begin with `spiffe://`, in lowercase.
    Scheme,
    /// The trust domain is empty or holds a character other than a lowercase letter, a digit,
    /// `.`, `-` and `_`.
    TrustDomain,
    /// A path segment is empty, `.` or `..`, or holds a character other than a letter, a digit,
    /// `.`, `-` and `_`.
    Path,
    /// It is longer than 2048 bytes.
    Length,
}

impl fmt::Display for InvalidSpiffeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scheme => f.write_str("a SPIFFE ID begins with spiffe://"),
            Self::TrustDomain => f.write_str(
                "a trust domain is not empty and holds only lowercase letters, digits, '.', '-' \
                 and '_'",
            ),
            Self::Path => f.write_str(
                "a SPIFFE ID's path segments are not empty, '.' or '..', and hold only letters, \
                 digits, '.', '-' and '_'",
            ),
            Self::Length => f.write_str("a SPIFFE ID is at most 2048 bytes"),
        }
    }
}

impl std::error::Error for InvalidSpiffeId {}

impl SpiffeId {
    /// The trust domain, without `spiffe://`.
    #[must_use]
    pub fn trust_domain(&self) -> &str {
        self.identity
            .issuer()
            .strip_prefix(SCHEME)
            .unwrap_or_default()
    }

    /// The SPIFFE ID as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.identity.subject()
    }

    /// The identity the SPIFFE ID is linked to a principal as: the issuer `spiffe://` and the
    /// trust domain, and the whole SPIFFE ID as the subject (issue #436).
    #[must_use]
    pub const fn identity(&self) -> &Identity {
        &self.identity
    }
}

/// Whether `issuer` has the form of a SPIFFE trust domain's, which only a SPIFFE ID presented
/// over mTLS is linked as: a bearer token's issuer may not take it (issue #436). The scheme is
/// compared without regard to case, as a URI's is.
#[must_use]
pub fn is_trust_domain_issuer(issuer: &str) -> bool {
    issuer
        .get(..SCHEME.len())
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case(SCHEME))
}

fn is_domain_char(character: char) -> bool {
    character.is_ascii_lowercase() || character.is_ascii_digit() || ".-_".contains(character)
}

fn is_path_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || ".-_".contains(character)
}

impl FromStr for SpiffeId {
    type Err = InvalidSpiffeId;

    fn from_str(text: &str) -> Result<Self, InvalidSpiffeId> {
        if text.len() > MAX_LENGTH {
            return Err(InvalidSpiffeId::Length);
        }
        let rest = text.strip_prefix(SCHEME).ok_or(InvalidSpiffeId::Scheme)?;
        let (domain, path) = rest.find('/').map_or((rest, ""), |at| rest.split_at(at));
        if domain.is_empty() || !domain.chars().all(is_domain_char) {
            return Err(InvalidSpiffeId::TrustDomain);
        }
        if !path.is_empty() {
            let segments = path.get(1..).unwrap_or("").split('/');
            for segment in segments {
                if segment.is_empty()
                    || segment == "."
                    || segment == ".."
                    || !segment.chars().all(is_path_char)
                {
                    return Err(InvalidSpiffeId::Path);
                }
            }
        }
        // A trust domain holds no whitespace and the text is not empty, so neither is refused.
        let identity = Identity::new(&format!("{SCHEME}{domain}"), text)
            .map_err(|_| InvalidSpiffeId::TrustDomain)?;
        Ok(Self { identity })
    }
}

impl fmt::Display for SpiffeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spiffe_id_names_its_trust_domain_and_is_linked_under_it() {
        let id: SpiffeId = "spiffe://prod.example/ns/ci/sa/runner".parse().unwrap();
        assert_eq!(id.trust_domain(), "prod.example");
        assert_eq!(id.as_str(), "spiffe://prod.example/ns/ci/sa/runner");
        assert_eq!(
            id.identity(),
            &Identity::new(
                "spiffe://prod.example",
                "spiffe://prod.example/ns/ci/sa/runner"
            )
            .unwrap()
        );
        let bare: SpiffeId = "spiffe://prod.example".parse().unwrap();
        assert_eq!(bare.trust_domain(), "prod.example");
    }

    #[test]
    fn text_outside_the_specifications_form_is_not_a_spiffe_id() {
        for (text, why) in [
            ("https://prod.example/runner", InvalidSpiffeId::Scheme),
            ("SPIFFE://prod.example/runner", InvalidSpiffeId::Scheme),
            ("spiffe:///runner", InvalidSpiffeId::TrustDomain),
            ("spiffe://Prod.example/runner", InvalidSpiffeId::TrustDomain),
            (
                "spiffe://prod.example:8443/runner",
                InvalidSpiffeId::TrustDomain,
            ),
            ("spiffe://prod.example/", InvalidSpiffeId::Path),
            ("spiffe://prod.example/a//b", InvalidSpiffeId::Path),
            ("spiffe://prod.example/a/../b", InvalidSpiffeId::Path),
            ("spiffe://prod.example/a/./b", InvalidSpiffeId::Path),
            ("spiffe://prod.example/a b", InvalidSpiffeId::Path),
            ("spiffe://prod.example/a?b", InvalidSpiffeId::Path),
        ] {
            assert_eq!(text.parse::<SpiffeId>(), Err(why), "{text}");
        }
        let long = format!("spiffe://prod.example/{}", "a".repeat(MAX_LENGTH));
        assert_eq!(long.parse::<SpiffeId>(), Err(InvalidSpiffeId::Length));
        // The control: the same shapes in the specification's form parse.
        for text in [
            "spiffe://prod.example/runner",
            "spiffe://prod_1.example-2/A.b-c_d/..e",
        ] {
            assert!(text.parse::<SpiffeId>().is_ok(), "{text}");
        }
    }

    #[test]
    fn an_issuer_beginning_with_the_spiffe_scheme_is_a_trust_domains() {
        assert!(is_trust_domain_issuer("spiffe://prod.example"));
        assert!(is_trust_domain_issuer("SPIFFE://prod.example"));
        assert!(!is_trust_domain_issuer("https://issuer.example"));
        assert!(!is_trust_domain_issuer("spiffe:"));
    }
}
