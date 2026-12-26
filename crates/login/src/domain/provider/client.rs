//! The clients the provider serves. Every one is public (RFC 6749, section 2.1): it holds no
//! secret, names itself by its id, and proves an authorization code is its own by PKCE.

use std::fmt;
use std::net::Ipv4Addr;
use std::str::FromStr;

/// A client's id (RFC 6749, section 2.2): one or more visible ASCII characters or spaces.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct ClientId(String);

/// Why a text is not a client id: it is empty or holds a character outside `%x20-7E`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct InvalidClientId;

impl fmt::Display for InvalidClientId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a client id is one or more visible ASCII characters")
    }
}

impl std::error::Error for InvalidClientId {}

impl FromStr for ClientId {
    type Err = InvalidClientId;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty() || !text.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
            return Err(InvalidClientId);
        }
        Ok(Self(text.to_owned()))
    }
}

impl ClientId {
    /// The id as requests and tokens carry it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ClientId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A redirect URI a client registered. A request's is compared with it character for character
/// (RFC 6749, section 3.1.2.3, and RFC 9700, section 4.1.3, which asks for an exact match). It is
/// https, or http to this machine alone (RFC 8252, section 7.3), so that no code crosses a network
/// in the clear.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RedirectUri(String);

/// Why a text is not a redirect URI.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InvalidRedirectUri {
    /// The text is not an absolute URI with a scheme and an authority.
    NotAbsolute,
    /// The URI carries a fragment, which a redirect URI may not (RFC 6749, section 3.1.2).
    Fragment,
    /// The URI holds whitespace, a control character or one outside ASCII.
    Form,
    /// The URI is not https, nor http to a loopback address or `localhost`.
    Scheme,
    /// The URI's authority is more than a host and a port.
    Authority,
}

impl fmt::Display for InvalidRedirectUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotAbsolute => "a redirect URI is absolute, with a scheme and an authority",
            Self::Fragment => "a redirect URI has no fragment",
            Self::Form => "a redirect URI holds only visible ASCII characters",
            Self::Scheme => "a redirect URI is https, or http to a loopback address or localhost",
            Self::Authority => "a redirect URI names a host and, after a colon, a port, no more",
        })
    }
}

impl std::error::Error for InvalidRedirectUri {}

impl FromStr for RedirectUri {
    type Err = InvalidRedirectUri;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if !text.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(InvalidRedirectUri::Form);
        }
        let (scheme, rest) = text
            .split_once("://")
            .ok_or(InvalidRedirectUri::NotAbsolute)?;
        let scheme_is_valid = scheme
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "+-.".contains(character));
        if !scheme_is_valid || rest.is_empty() || rest.starts_with('/') {
            return Err(InvalidRedirectUri::NotAbsolute);
        }
        if text.contains('#') {
            return Err(InvalidRedirectUri::Fragment);
        }
        let authority = rest.split(['/', '?']).next().unwrap_or(rest);
        let host = host(authority).ok_or(InvalidRedirectUri::Authority)?;
        let to_this_machine = host == "localhost"
            || host == "[::1]"
            || host.parse::<Ipv4Addr>().is_ok_and(|v4| v4.is_loopback());
        match scheme {
            "https" => {}
            "http" if to_this_machine => {}
            _ => return Err(InvalidRedirectUri::Scheme),
        }
        Ok(Self(text.to_owned()))
    }
}

/// The host of `authority`, a name, an IPv4 address or an IPv6 one in brackets, before a port where
/// it has one; `None` where it holds anything else, as a user name.
fn host(authority: &str) -> Option<&str> {
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.ends_with(']') => (host, Some(port)),
        _ => (authority, None),
    };
    let port_is_valid = port.is_none_or(|port| {
        port.parse::<u16>()
            .is_ok_and(|_| port.bytes().all(|byte| byte.is_ascii_digit()))
    });
    let is_bracketed = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .is_some_and(|inner| inner.parse::<std::net::Ipv6Addr>().is_ok());
    let is_plain = !host.is_empty()
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.'));
    (port_is_valid && (is_plain || is_bracketed)).then_some(host)
}

impl RedirectUri {
    /// The URI's scheme, host and port, `https://app.example.com:8443`.
    #[must_use]
    pub fn origin(&self) -> &str {
        let authority = self.0.find("://").map_or(0, |at| at + "://".len());
        let end = self
            .0
            .get(authority..)
            .and_then(|rest| rest.find(['/', '?']))
            .map_or(self.0.len(), |at| authority + at);
        self.0.get(..end).unwrap_or(&self.0)
    }

    /// The URI as the client registered it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A public client and the grants it may use.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Client {
    id: ClientId,
    redirect_uris: Vec<RedirectUri>,
    device_grant: bool,
}

impl Client {
    /// The client `id`, which may use the authorization code grant with the `redirect_uris` it
    /// registered, where it registered any, and the device authorization grant where
    /// `device_grant` is set.
    #[must_use]
    pub fn new(id: ClientId, redirect_uris: Vec<RedirectUri>, device_grant: bool) -> Self {
        Self {
            id,
            redirect_uris,
            device_grant,
        }
    }

    /// The client's id.
    #[must_use]
    pub fn id(&self) -> &ClientId {
        &self.id
    }

    /// The registered redirect URI that is exactly `uri`, if any.
    #[must_use]
    pub fn redirect_uri(&self, uri: &str) -> Option<&RedirectUri> {
        self.redirect_uris
            .iter()
            .find(|registered| registered.as_str() == uri)
    }

    /// Whether the client may use the authorization code grant: it registered a redirect URI.
    #[must_use]
    pub fn takes_authorization_code(&self) -> bool {
        !self.redirect_uris.is_empty()
    }

    /// Whether the client may use the device authorization grant (RFC 8628).
    #[must_use]
    pub fn takes_device_grant(&self) -> bool {
        self.device_grant
    }
}

/// The clients the provider serves, each under a distinct id.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Clients(Vec<Client>);

/// Why a set of clients was refused: two of them have the same id.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DuplicateClient(pub ClientId);

impl fmt::Display for DuplicateClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "two clients have the id {}", self.0)
    }
}

impl std::error::Error for DuplicateClient {}

impl Clients {
    /// The set of `clients`.
    ///
    /// # Errors
    ///
    /// [`DuplicateClient`] where two of them have the same id.
    pub fn new(clients: Vec<Client>) -> Result<Self, DuplicateClient> {
        for (index, client) in clients.iter().enumerate() {
            if clients
                .iter()
                .skip(index + 1)
                .any(|other| other.id == client.id)
            {
                return Err(DuplicateClient(client.id.clone()));
            }
        }
        Ok(Self(clients))
    }

    /// The client whose id is `id`, if the provider serves one.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Client> {
        self.0.iter().find(|client| client.id.as_str() == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn a_redirect_uri_matches_only_character_for_character() {
        let web = client("web", &["https://app.example.com/callback"], false);

        assert!(
            web.redirect_uri("https://app.example.com/callback")
                .is_some()
        );
        assert!(
            web.redirect_uri("https://app.example.com/callback/")
                .is_none()
        );
        assert!(
            web.redirect_uri("https://APP.example.com/callback")
                .is_none()
        );
    }

    #[test]
    fn the_grants_a_client_takes_follow_what_it_registered() {
        let device = client("ch", &[], true);
        let web = client("web", &["https://app.example.com/callback"], false);

        assert!(device.takes_device_grant());
        assert!(!device.takes_authorization_code());
        assert!(web.takes_authorization_code());
        assert!(!web.takes_device_grant());
    }

    #[test]
    fn refuses_a_redirect_uri_that_is_relative_or_has_a_fragment() {
        assert!(
            "http://127.0.0.1:8400/callback"
                .parse::<RedirectUri>()
                .is_ok()
        );

        assert_eq!(
            "/callback".parse::<RedirectUri>(),
            Err(InvalidRedirectUri::NotAbsolute)
        );
        assert_eq!(
            "https:///callback".parse::<RedirectUri>(),
            Err(InvalidRedirectUri::NotAbsolute)
        );
        assert_eq!(
            "https://app.example.com/callback#done".parse::<RedirectUri>(),
            Err(InvalidRedirectUri::Fragment)
        );
    }

    #[test]
    fn takes_https_anywhere_and_http_only_to_this_machine() {
        for (taken, origin) in [
            (
                "https://app.example.com/callback",
                "https://app.example.com",
            ),
            (
                "https://app.example.com:8443?a=b",
                "https://app.example.com:8443",
            ),
            ("https://app.example.com", "https://app.example.com"),
            ("http://127.0.0.1:8400/callback", "http://127.0.0.1:8400"),
            ("http://[::1]:8400/callback", "http://[::1]:8400"),
            ("http://[::1]/callback", "http://[::1]"),
            ("http://localhost/callback", "http://localhost"),
        ] {
            let uri: RedirectUri = taken.parse().unwrap();
            assert_eq!(uri.origin(), origin);
        }
        for refused in [
            "http://app.example.com/callback",
            "http://localhost.example.com/callback",
            "http://10.0.0.1/callback",
            "http://[2001:db8::1]/callback",
            "myapp://callback",
        ] {
            assert_eq!(
                refused.parse::<RedirectUri>(),
                Err(InvalidRedirectUri::Scheme),
                "{refused}"
            );
        }
    }

    #[test]
    fn refuses_an_authority_that_is_more_than_a_host_and_a_port() {
        for refused in [
            "https://app.example.com@evil.example/callback",
            "https://app.example.com;script-src/callback",
            "https://app.example.com:/callback",
            "https://app.example.com:+443/callback",
            "https://app.example.com:70000/callback",
            "https://app.example.com\\@evil.example/",
            "https://*/callback",
            "https://[::1/callback",
        ] {
            assert_eq!(
                refused.parse::<RedirectUri>(),
                Err(InvalidRedirectUri::Authority),
                "{refused}"
            );
        }
        assert_eq!(
            "https://app.example.com/c\u{e9}".parse::<RedirectUri>(),
            Err(InvalidRedirectUri::Form)
        );
    }

    #[test]
    fn refuses_two_clients_with_one_id() {
        assert!(Clients::new(vec![client("ch", &[], true), client("web", &[], false)]).is_ok());

        assert_eq!(
            Clients::new(vec![client("ch", &[], true), client("ch", &[], false)]),
            Err(DuplicateClient("ch".parse().unwrap()))
        );
    }

    #[test]
    fn refuses_an_empty_client_id_and_one_outside_visible_ascii() {
        assert!("ch".parse::<ClientId>().is_ok());

        assert_eq!("".parse::<ClientId>(), Err(InvalidClientId));
        assert_eq!("c\u{e9}".parse::<ClientId>(), Err(InvalidClientId));
    }
}
