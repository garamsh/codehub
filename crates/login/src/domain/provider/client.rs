//! The clients the provider serves. Every one is public (RFC 6749, section 2.1): it holds no
//! secret, names itself by its id, and proves an authorization code is its own by PKCE.

use std::fmt;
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
/// (RFC 6749, section 3.1.2.3, and RFC 9700, section 4.1.3, which asks for an exact match).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RedirectUri(String);

/// Why a text is not a redirect URI.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InvalidRedirectUri {
    /// The text is not an absolute URI with a scheme and an authority.
    NotAbsolute,
    /// The URI carries a fragment, which a redirect URI may not (RFC 6749, section 3.1.2).
    Fragment,
    /// The URI holds whitespace or a control character.
    Form,
}

impl fmt::Display for InvalidRedirectUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotAbsolute => "a redirect URI is absolute, with a scheme and an authority",
            Self::Fragment => "a redirect URI has no fragment",
            Self::Form => "a redirect URI holds no whitespace or control character",
        })
    }
}

impl std::error::Error for InvalidRedirectUri {}

impl FromStr for RedirectUri {
    type Err = InvalidRedirectUri;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
        {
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
        Ok(Self(text.to_owned()))
    }
}

impl RedirectUri {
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
