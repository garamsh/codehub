//! The client data a browser collects for a ceremony and the authenticator signs over
//! (WebAuthn Level 3, section 5.8.1): the ceremony's type, its challenge and the origin of the
//! page that ran it.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;

/// The most bytes of client data taken.
pub const MAX_CLIENT_DATA: usize = 8 * 1024;

/// The client data's members the login module reads; any other member is ignored, as the
/// specification asks (section 5.8.1, "other members").
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ClientData {
    /// `type`: `webauthn.create` for a registration, `webauthn.get` for an assertion.
    pub kind: String,
    /// `challenge`, decoded from base64url; `None` where it is not base64url.
    pub challenge: Option<Vec<u8>>,
    /// `origin`: the origin of the page that ran the ceremony.
    pub origin: String,
    /// `crossOrigin`: whether that page was in a frame of another origin; absent is false.
    pub cross_origin: bool,
    /// `topOrigin`: the origin of the page that framed it, where it was framed.
    pub top_origin: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Members {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
    cross_origin: Option<bool>,
    top_origin: Option<String>,
}

/// Why client data is refused.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ClientDataError {
    /// It is longer than [`MAX_CLIENT_DATA`].
    TooLarge,
    /// It is not one JSON object holding a text `type`, `challenge` and `origin`, each once, a
    /// `crossOrigin` that is a boolean and a `topOrigin` that is a text where given; carries why.
    Form(String),
}

impl fmt::Display for ClientDataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("the client data is too large"),
            Self::Form(reason) => write!(f, "the client data: {reason}"),
        }
    }
}

impl std::error::Error for ClientDataError {}

impl TryFrom<&[u8]> for ClientData {
    type Error = ClientDataError;

    /// The client data of `json`, the UTF-8 bytes the authenticator signed over.
    fn try_from(json: &[u8]) -> Result<Self, Self::Error> {
        if json.len() > MAX_CLIENT_DATA {
            return Err(ClientDataError::TooLarge);
        }
        let members: Members = serde_json::from_slice(json)
            .map_err(|error| ClientDataError::Form(error.to_string()))?;
        Ok(Self {
            kind: members.kind,
            challenge: URL_SAFE_NO_PAD.decode(members.challenge).ok(),
            origin: members.origin,
            cross_origin: members.cross_origin.unwrap_or(false),
            top_origin: members.top_origin,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_members_and_ignores_others() {
        let json = br#"{"type":"webauthn.get","challenge":"AQID","origin":"https:\/\/login.example.com","crossOrigin":false,"other_keys_can_be_added_here":"x"}"#;
        assert_eq!(
            ClientData::try_from(json.as_slice()),
            Ok(ClientData {
                kind: "webauthn.get".to_owned(),
                challenge: Some(vec![1, 2, 3]),
                origin: "https://login.example.com".to_owned(),
                cross_origin: false,
                top_origin: None,
            })
        );
        let without_cross_origin = br#"{"type":"webauthn.get","challenge":"AQID","origin":"o"}"#;
        assert!(
            !ClientData::try_from(without_cross_origin.as_slice())
                .unwrap()
                .cross_origin
        );
    }

    #[test]
    fn refuses_a_member_given_twice_and_takes_it_given_once() {
        let once = br#"{"type":"webauthn.get","challenge":"AQID","origin":"https://a.example"}"#;
        assert!(ClientData::try_from(once.as_slice()).is_ok());
        let twice = br#"{"type":"webauthn.get","challenge":"AQID","origin":"https://a.example","origin":"https://b.example"}"#;
        assert!(matches!(
            ClientData::try_from(twice.as_slice()),
            Err(ClientDataError::Form(_))
        ));
    }

    #[test]
    fn refuses_data_past_the_cap_or_missing_a_member_or_not_json() {
        let mut long =
            br#"{"type":"webauthn.get","challenge":"AQID","origin":"o","pad":""#.to_vec();
        long.resize(MAX_CLIENT_DATA - 2, b'a');
        long.extend(br#""}"#);
        assert!(ClientData::try_from(long.as_slice()).is_ok());
        long.insert(long.len() - 2, b'a');
        assert_eq!(
            ClientData::try_from(long.as_slice()),
            Err(ClientDataError::TooLarge)
        );

        let no_origin = br#"{"type":"webauthn.get","challenge":"AQID"}"#;
        assert!(ClientData::try_from(no_origin.as_slice()).is_err());
        assert!(ClientData::try_from(b"not json".as_slice()).is_err());
        let trailing = br#"{"type":"webauthn.get","challenge":"AQID","origin":"o"} x"#;
        assert!(ClientData::try_from(trailing.as_slice()).is_err());
    }

    #[test]
    fn a_challenge_that_is_not_base64url_reads_as_none() {
        let json = br#"{"type":"webauthn.get","challenge":"AQ+D","origin":"o"}"#;
        assert_eq!(
            ClientData::try_from(json.as_slice()).unwrap().challenge,
            None
        );
    }
}
