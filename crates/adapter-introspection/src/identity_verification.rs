use std::fmt::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use app::domain::organisation::actor::{Act, ActEntry};
use app::domain::organisation::credential::Credential;
use app::domain::organisation::delegation::{Binding, Scope, TokenTerms};
use app::domain::organisation::principal::Identity;
use app::port::driven::organisation::identity_verification::{
    IdentityError, IdentityVerification, Verified,
};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use serde_json::value::RawValue;

/// Identity verification by RFC 7662 token introspection. Every verification is one request to
/// the endpoint, authenticated as the configured client; nothing is cached.
pub struct IntrospectionIdentityVerification {
    http: reqwest::Client,
    endpoint: String,
    client_id: String,
    client_secret: String,
    issuer: String,
    audience: String,
}

/// The members of an introspection response (RFC 7662 §2.2) the verification reads.
#[derive(Deserialize)]
struct Response {
    active: bool,
    iss: Option<String>,
    sub: Option<String>,
    aud: Option<Audience>,
    /// The party acting for `sub` (RFC 8693 §4.1), read whatever its shape so that a malformed
    /// one is refused rather than taken for none. It is kept unparsed until the token's own rules
    /// are checked, so that one nested deeper than the parser descends refuses the token, as the
    /// claims of a JWT that cannot be read do, rather than failing the endpoint's answer.
    #[serde(default, deserialize_with = "present")]
    act: Option<Box<RawValue>>,
    /// The client the token was issued to (RFC 7662 §2.2), the device for a bot's token
    /// (ADR 0100); recorded where it is a string. Unparsed for the same reason as `act`.
    #[serde(default)]
    client_id: Option<Box<RawValue>>,
    /// The workspace or run the token was obtained for, recorded where it is a string. Read
    /// whatever its shape, since a response that carries it without `act` is refused.
    #[serde(default, deserialize_with = "present")]
    bot_run: Option<Box<RawValue>>,
    /// When the token was issued, read where it is a whole number of seconds. Unparsed for the
    /// same reason as `act`, as are the members below.
    #[serde(default)]
    iat: Option<Box<RawValue>>,
    /// When the token expires, read where it is a whole number of seconds.
    #[serde(default)]
    exp: Option<Box<RawValue>>,
    /// The token's scope, read where it is a string.
    #[serde(default)]
    scope: Option<Box<RawValue>>,
    /// The key the token is bound to (RFC 7800, RFC 9449 §6.2, RFC 8705 §3.2), read whatever its
    /// shape so that a malformed one is refused rather than taken for none.
    #[serde(default, deserialize_with = "present")]
    cnf: Option<Box<RawValue>>,
}

/// The whole number of seconds a member holds; any other member is taken for none.
fn seconds(member: Option<&RawValue>) -> Option<u64> {
    member.and_then(|member| serde_json::from_str(member.get()).ok())
}

/// The key `cnf` binds a token to: a string `jkt` (RFC 9449) or a string `x5t#S256` (RFC 8705),
/// one and not both. Anything else is a `cnf` no request can prove, and its token is rejected.
fn binding(cnf: &RawValue) -> Result<Binding, IdentityError> {
    let cnf: Value = serde_json::from_str(cnf.get()).map_err(|_| IdentityError::Rejected)?;
    let object = cnf.as_object().ok_or(IdentityError::Rejected)?;
    let key = object.get("jkt");
    let certificate = object.get("x5t#S256");
    if let (Some(Value::String(thumbprint)), None) = (key, certificate) {
        return Ok(Binding::Key(thumbprint.clone()));
    }
    if let (None, Some(Value::String(thumbprint))) = (key, certificate) {
        return Ok(Binding::Certificate(thumbprint.clone()));
    }
    Err(IdentityError::Rejected)
}

/// A member that is present, `null` included, as `Some`; an absent one takes the default, `None`.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Box<RawValue>>, D::Error> {
    Box::<RawValue>::deserialize(deserializer).map(Some)
}

/// The text of a member that is a string; any other member is not recorded.
fn text(member: Option<&RawValue>) -> Option<String> {
    member.and_then(|member| serde_json::from_str(member.get()).ok())
}

/// The `act` objects of `act`, outermost first: each an object with a string `sub` and, where it
/// names one, a string `iss` (ADR 0101). Anything else is a malformed `act`, and its token is
/// rejected.
fn act_entries(act: &Value) -> Result<Vec<ActEntry<'_>>, IdentityError> {
    let mut entries = Vec::new();
    let mut next = Some(act);
    while let Some(member) = next {
        let object = member.as_object().ok_or(IdentityError::Rejected)?;
        let subject = object
            .get("sub")
            .and_then(Value::as_str)
            .ok_or(IdentityError::Rejected)?;
        let issuer = match object.get("iss") {
            None => None,
            Some(issuer) => Some(issuer.as_str().ok_or(IdentityError::Rejected)?),
        };
        entries.push(ActEntry { issuer, subject });
        next = object.get("act");
    }
    Ok(entries)
}

/// `aud` is a string or an array of strings (RFC 7519 §4.1.3).
#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

impl Audience {
    fn contains(&self, audience: &str) -> bool {
        match self {
            Self::One(one) => one == audience,
            Self::Many(many) => many.iter().any(|candidate| candidate == audience),
        }
    }

    /// Whether this is `audience` as a single string and nothing else (ADR 0102).
    fn is_only(&self, audience: &str) -> bool {
        match self {
            Self::One(one) => one == audience,
            Self::Many(_) => false,
        }
    }
}

impl IntrospectionIdentityVerification {
    /// A verifier that posts tokens to `endpoint`, authenticating with `client_id` and
    /// `client_secret`, and accepts those issued for `audience`. A response without `iss` names
    /// `issuer`.
    ///
    /// # Errors
    ///
    /// [`IdentityError::Backend`] where the HTTP client cannot be built.
    pub fn new(
        endpoint: &str,
        client_id: &str,
        client_secret: &str,
        issuer: &str,
        audience: &str,
        timeout: Duration,
    ) -> Result<Self, IdentityError> {
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(backend)?;
        Ok(Self {
            http,
            endpoint: endpoint.to_owned(),
            client_id: client_id.to_owned(),
            client_secret: client_secret.to_owned(),
            issuer: issuer.to_owned(),
            audience: audience.to_owned(),
        })
    }
}

#[async_trait::async_trait]
impl IdentityVerification for IntrospectionIdentityVerification {
    async fn verify(&self, credential: &Credential) -> Result<Verified, IdentityError> {
        let response = self
            .http
            .post(&self.endpoint)
            .basic_auth(
                form_urlencode(&self.client_id),
                Some(form_urlencode(&self.client_secret)),
            )
            .form(&[("token", credential.as_str())])
            .send()
            .await
            .map_err(backend)?
            .error_for_status()
            .map_err(backend)?;
        let response: Response = response.json().await.map_err(backend)?;
        if !response.active {
            return Err(IdentityError::Rejected);
        }
        if !response
            .aud
            .as_ref()
            .is_some_and(|audience| audience.contains(&self.audience))
        {
            return Err(IdentityError::Rejected);
        }
        let terms = TokenTerms {
            sole_audience: response
                .aud
                .as_ref()
                .is_some_and(|audience| audience.is_only(&self.audience)),
            issued_at: seconds(response.iat.as_deref()),
            expires_at: seconds(response.exp.as_deref()),
            scope: text(response.scope.as_deref()).map(|scope| Scope::parse(&scope)),
            binding: response.cnf.as_deref().map(binding).transpose()?,
        };
        let subject = response.sub.ok_or(IdentityError::Rejected)?;
        let issuer = response.iss.as_deref().unwrap_or(&self.issuer);
        let identity = Identity::new(issuer, &subject).map_err(|_| IdentityError::Rejected)?;
        let act = match &response.act {
            // A `bot_run` names a bot's run, so a token carrying one without `act` would be taken
            // for its owner's own call, with the owner's whole authority (ADR 0102).
            None if response.bot_run.is_some() => return Err(IdentityError::Rejected),
            None => None,
            Some(act) => {
                let act: Value =
                    serde_json::from_str(act.get()).map_err(|_| IdentityError::Rejected)?;
                Act::from_entries(
                    issuer,
                    act_entries(&act)?,
                    text(response.client_id.as_deref()),
                    text(response.bot_run.as_deref()),
                )
                .map_err(|_| IdentityError::Rejected)?
                .map(|act| {
                    terms
                        .delegation(unix_now())
                        .map(|delegation| act.delegated(delegation))
                        .map_err(|_| IdentityError::Rejected)
                })
                .transpose()?
            }
        };
        Ok(Verified {
            identity,
            act,
            binding: terms.binding,
        })
    }
}

/// Now, in seconds since the Unix epoch; a clock set before 1970 reads the epoch.
fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn backend(error: reqwest::Error) -> IdentityError {
    IdentityError::Backend(error.to_string())
}

/// `text` in the `application/x-www-form-urlencoded` byte serialisation, which RFC 6749 §2.3.1
/// applies to the client id and secret before they are joined for HTTP Basic.
fn form_urlencode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'*' | b'-' | b'.' | b'_' => encoded.push(char::from(byte)),
            b' ' => encoded.push('+'),
            _ if byte.is_ascii_alphanumeric() => encoded.push(char::from(byte)),
            // Writing to a String does not fail.
            _ => {
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
    }
    encoded
}
