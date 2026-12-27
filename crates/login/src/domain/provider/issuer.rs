//! The login module's issuer identifier and codehub's audience, the two names every token it issues
//! carries (ADR 0108).

use std::fmt;
use std::str::FromStr;

/// The issuer identifier: an https origin, which is the tokens' `iss` and the base of the discovery
/// document's location (OpenID Connect Discovery 1.0, sections 3 and 4; ADR 0108). It has no path:
/// the module's routes are at the root of its host and its cookies are the host's, so an issuer
/// under a path would name endpoints that answer nothing (issue #618).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Issuer(String);

/// Why a text is not an issuer identifier.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InvalidIssuer {
    /// The URL's scheme is not `https`.
    NotHttps,
    /// The URL names no host.
    NoHost,
    /// The URL carries a query or a fragment, which an issuer identifier may not.
    QueryOrFragment,
    /// The URL ends with a slash, which would double the slash before every path under it.
    TrailingSlash,
    /// The URL has a path.
    Path,
    /// The URL holds whitespace or a control character.
    Form,
}

impl fmt::Display for InvalidIssuer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotHttps => "the issuer is an https URL",
            Self::NoHost => "the issuer's URL names a host",
            Self::QueryOrFragment => "the issuer's URL has no query or fragment",
            Self::TrailingSlash => "the issuer's URL does not end with a slash",
            Self::Path => "the issuer's URL has no path: it is an origin, https://host",
            Self::Form => "the issuer's URL holds no whitespace or control character",
        })
    }
}

impl std::error::Error for InvalidIssuer {}

impl FromStr for Issuer {
    type Err = InvalidIssuer;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
        {
            return Err(InvalidIssuer::Form);
        }
        let rest = text
            .strip_prefix("https://")
            .ok_or(InvalidIssuer::NotHttps)?;
        if rest.is_empty() || rest.starts_with('/') {
            return Err(InvalidIssuer::NoHost);
        }
        if text.contains(['?', '#']) {
            return Err(InvalidIssuer::QueryOrFragment);
        }
        if text.ends_with('/') {
            return Err(InvalidIssuer::TrailingSlash);
        }
        if rest.contains('/') {
            return Err(InvalidIssuer::Path);
        }
        Ok(Self(text.to_owned()))
    }
}

impl Issuer {
    /// The identifier as the tokens carry it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The URL of `path`, which starts with a slash, under the issuer.
    #[must_use]
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.0)
    }
}

/// The audience the login module issues access tokens for: codehub's one audience, the only `aud`
/// a token carries (ADR 0028, ADR 0108).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Audience(String);

/// Why a text is not an audience: it is empty or holds whitespace.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct InvalidAudience;

impl fmt::Display for InvalidAudience {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the audience is a non-empty text without whitespace")
    }
}

impl std::error::Error for InvalidAudience {}

impl FromStr for Audience {
    type Err = InvalidAudience;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty()
            || text
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
        {
            return Err(InvalidAudience);
        }
        Ok(Self(text.to_owned()))
    }
}

impl Audience {
    /// The audience as a token's `aud` carries it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_https_url_is_an_issuer_and_paths_go_under_it() {
        let issuer: Issuer = "https://login.example.com:8443".parse().unwrap();

        assert_eq!(
            issuer.url("/.well-known/openid-configuration"),
            "https://login.example.com:8443/.well-known/openid-configuration"
        );
    }

    #[test]
    fn refuses_an_issuer_that_is_not_https_or_carries_more_than_a_location() {
        assert!("https://login.example.com".parse::<Issuer>().is_ok());

        assert_eq!(
            "http://login.example.com".parse::<Issuer>(),
            Err(InvalidIssuer::NotHttps)
        );
        assert_eq!("https://".parse::<Issuer>(), Err(InvalidIssuer::NoHost));
        assert_eq!(
            "https://login.example.com?tenant=a".parse::<Issuer>(),
            Err(InvalidIssuer::QueryOrFragment)
        );
        assert_eq!(
            "https://login.example.com/".parse::<Issuer>(),
            Err(InvalidIssuer::TrailingSlash)
        );
        assert_eq!(
            "https://login.example.com/codehub".parse::<Issuer>(),
            Err(InvalidIssuer::Path)
        );
        assert_eq!(
            "https://login.example.com /a".parse::<Issuer>(),
            Err(InvalidIssuer::Form)
        );
    }

    #[test]
    fn refuses_an_empty_audience_and_one_with_whitespace() {
        assert!("codehub".parse::<Audience>().is_ok());

        assert_eq!("".parse::<Audience>(), Err(InvalidAudience));
        assert_eq!("code hub".parse::<Audience>(), Err(InvalidAudience));
    }
}
