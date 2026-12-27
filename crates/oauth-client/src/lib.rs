//! An OAuth 2.0 client that obtains bearer tokens by the client credentials grant (RFC 6749 §4.4)
//! from one token endpoint (ADR 0042, ADR 0044).
//!
//! The client authenticates by a signed assertion (`private_key_jwt`, RFC 7523 as updated by
//! RFC 10070), never by a shared secret (ADR 0124). A token is asked for an organisation: the
//! client id names the organisation and each organisation holds its own token. Tokens are held in
//! memory until they are within a few seconds of their `expires_in`; a refusal of the client as
//! `unauthorized_client` is a distinct outcome, and is never held.
//!
//! The client id is sent as the `client_id` parameter. The assertion's `iss` and `sub` are the
//! client id, its `aud` is the issuer identifier as one string, its lifetime is 30 seconds, it
//! carries a fresh `jti`, and its header has `typ` `client-authentication+jwt` and the `kid` of
//! the key that signed it. The assertion is signed by a [`jwt_signer::Signer`], with a key in a
//! file or in OpenBao Transit (ADR 0068); the algorithm follows the key.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use jwt_signer::Signer;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};

/// A token is replaced when it is this close to its expiry.
const EXPIRY_MARGIN: Duration = Duration::from_secs(5);

/// How long an assertion is valid.
const ASSERTION_LIFETIME: Duration = Duration::from_secs(30);

/// The placeholder of a client id template that the organisation replaces.
pub const ORGANISATION_PLACEHOLDER: &str = "{organisation}";

/// The `typ` header of a client authentication assertion (RFC 10070).
const ASSERTION_TYPE: &str = "client-authentication+jwt";

/// The `client_assertion_type` of an assertion signed by the client (RFC 7523 §2.2).
const CLIENT_ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";

/// How the client proves who it is to the token endpoint.
pub enum Authentication {
    /// A signed assertion for each token request, one client per organisation.
    PrivateKeyJwt {
        /// The client id with [`ORGANISATION_PLACEHOLDER`] where the organisation goes.
        client_id_template: String,
        /// What signs the assertion.
        signer: Arc<dyn Signer>,
        /// The issuer identifier of the token endpoint's server, the assertion's `aud`.
        issuer: String,
    },
}

/// The certificate authorities one client trusts in place of the system roots (ADR 0059).
///
/// A pinned client accepts a server whose chain ends at any certificate of the bundle and no
/// other, a system-trusted authority included.
#[derive(Clone)]
pub struct PinnedCa(Vec<reqwest::Certificate>);

impl PinnedCa {
    /// The certificates of a PEM bundle: one or several, in any order.
    ///
    /// # Errors
    ///
    /// [`InvalidClient`] where the bytes are not PEM certificates or hold none.
    pub fn from_pem(pem: &[u8]) -> Result<Self, InvalidClient> {
        let certificates = reqwest::Certificate::from_pem_bundle(pem)
            .map_err(|error| InvalidClient(format!("the CA bundle is not valid: {error}")))?;
        if certificates.is_empty() {
            return Err(InvalidClient(
                "the CA bundle holds no certificate".to_owned(),
            ));
        }
        Ok(Self(certificates))
    }
}

/// An HTTP client whose requests each take at most `timeout`, trusting only `ca` where given and
/// the system roots otherwise.
///
/// # Errors
///
/// A description where the client cannot be built.
pub fn http_client(ca: Option<&PinnedCa>, timeout: Duration) -> Result<reqwest::Client, String> {
    let builder = reqwest::Client::builder().timeout(timeout);
    let builder = match ca {
        Some(ca) => builder.tls_certs_only(ca.0.iter().cloned()),
        None => builder,
    };
    builder.build().map_err(|error| error.to_string())
}

/// Why a client cannot be built.
#[derive(Debug, PartialEq, Eq)]
pub struct InvalidClient(String);

impl fmt::Display for InvalidClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidClient {}

/// Why no token was obtained.
#[derive(Debug, PartialEq, Eq)]
pub enum TokenError {
    /// The token endpoint refused the client as `unauthorized_client` (RFC 6749 §5.2): it has no
    /// authority to ask for a token, which for an organisation means it is not set up for it.
    UnauthorizedClient,
    /// The token could not be obtained for any other reason; carries a description.
    Failed(String),
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnauthorizedClient => f.write_str("the token endpoint refused the client"),
            Self::Failed(description) => f.write_str(description),
        }
    }
}

impl std::error::Error for TokenError {}

/// A bearer token. Its value shows only in [`Token::as_str`], never in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    /// The token as it goes in `Authorization: Bearer <token>`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(..)")
    }
}

/// A held token and the time after which it is replaced; `None` where the endpoint named no
/// lifetime, so that it is kept until it is refused.
struct Held {
    token: Token,
    expires_at: Option<Instant>,
}

impl Held {
    fn is_fresh(&self, now: Instant) -> bool {
        self.expires_at
            .is_none_or(|expires_at| now + EXPIRY_MARGIN < expires_at)
    }
}

/// The tokens held, by the organisation they are for.
fn store(held: &mut HashMap<String, Held>, now: Instant, key: String, token: Held) {
    held.retain(|_, held| held.is_fresh(now));
    held.insert(key, token);
}

/// A client of one token endpoint. Build one and share it by reference.
pub struct TokenClient {
    http: reqwest::Client,
    token_endpoint: String,
    audience: Option<String>,
    client_id_template: String,
    signer: Arc<dyn Signer>,
    issuer: String,
    held: Mutex<HashMap<String, Held>>,
    /// One lock per organisation, so that concurrent misses for one organisation make one
    /// request; the lock over the map is never held across a request.
    flights: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// The claims of a client authentication assertion.
#[derive(Serialize)]
struct Claims<'a> {
    iss: &'a str,
    sub: &'a str,
    aud: &'a str,
    iat: u64,
    exp: u64,
    jti: String,
}

/// The members of a token response (RFC 6749 §5.1) the client reads.
#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    token_type: String,
    expires_in: Option<u64>,
}

/// The member of an error response (RFC 6749 §5.2) the client reads.
#[derive(Deserialize)]
struct ErrorResponse {
    error: String,
}

impl TokenClient {
    /// A client of `token_endpoint`, adding `audience` to each token request where given and
    /// trusting only `ca` there where given.
    ///
    /// # Errors
    ///
    /// [`InvalidClient`] where the HTTP client cannot be built, or where the client id template
    /// has no [`ORGANISATION_PLACEHOLDER`].
    pub fn new(
        token_endpoint: &str,
        audience: Option<String>,
        authentication: Authentication,
        ca: Option<&PinnedCa>,
        timeout: Duration,
    ) -> Result<Self, InvalidClient> {
        let http = http_client(ca, timeout).map_err(InvalidClient)?;
        let Authentication::PrivateKeyJwt {
            client_id_template,
            signer,
            issuer,
        } = authentication;
        if !client_id_template.contains(ORGANISATION_PLACEHOLDER) {
            return Err(InvalidClient(format!(
                "the client id template has no {ORGANISATION_PLACEHOLDER}"
            )));
        }
        Ok(Self {
            http,
            token_endpoint: token_endpoint.to_owned(),
            audience,
            client_id_template,
            signer,
            issuer,
            held: Mutex::new(HashMap::new()),
            flights: Mutex::new(HashMap::new()),
        })
    }

    /// The token for `organisation`: the held one while it is fresh, and a newly obtained one
    /// otherwise. Concurrent calls that find none fresh share one request.
    ///
    /// # Errors
    ///
    /// [`TokenError::UnauthorizedClient`] where the endpoint refuses the client for the
    /// organisation, and [`TokenError::Failed`] for any other failure.
    pub async fn token(&self, organisation: &str) -> Result<Token, TokenError> {
        if let Some(token) = self.fresh(organisation, None) {
            return Ok(token);
        }
        let flight = self.flight(organisation);
        let _turn = flight.lock().await;
        if let Some(token) = self.fresh(organisation, None) {
            return Ok(token);
        }
        self.fetch(organisation).await
    }

    /// A newly obtained token for `organisation`, which replaces the held one; for a caller whose
    /// token `rejected` the resource server refused. Where another caller has already replaced
    /// `rejected`, that token is returned and no request is made.
    ///
    /// # Errors
    ///
    /// As [`TokenClient::token`].
    pub async fn renewed(&self, organisation: &str, rejected: &Token) -> Result<Token, TokenError> {
        let flight = self.flight(organisation);
        let _turn = flight.lock().await;
        if let Some(token) = self.fresh(organisation, Some(rejected)) {
            return Ok(token);
        }
        self.fetch(organisation).await
    }

    /// The token held for `organisation` while it is fresh and is not `except`.
    fn fresh(&self, organisation: &str, except: Option<&Token>) -> Option<Token> {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(organisation)
            .filter(|held| held.is_fresh(Instant::now()))
            .map(|held| held.token.clone())
            .filter(|token| Some(token) != except)
    }

    fn flight(&self, organisation: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut flights = self.flights.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(flights.entry(organisation.to_owned()).or_default())
    }

    /// Obtains a token for `organisation` and holds it.
    async fn fetch(&self, organisation: &str) -> Result<Token, TokenError> {
        let (token, expires_in) = self.obtain(organisation).await?;
        let now = Instant::now();
        let held = Held {
            token: token.clone(),
            expires_at: expires_in.map(|seconds| now + Duration::from_secs(seconds)),
        };
        store(
            &mut self.held.lock().unwrap_or_else(PoisonError::into_inner),
            now,
            organisation.to_owned(),
            held,
        );
        Ok(token)
    }

    async fn obtain(&self, organisation: &str) -> Result<(Token, Option<u64>), TokenError> {
        let client_id = self
            .client_id_template
            .replace(ORGANISATION_PLACEHOLDER, organisation);
        let assertion = client_assertion(self.signer.as_ref(), &self.issuer, &client_id).await?;
        let mut form = vec![
            ("grant_type", "client_credentials".to_owned()),
            ("client_id", client_id),
        ];
        form.extend(assertion);
        if let Some(audience) = &self.audience {
            form.push(("audience", audience.clone()));
        }
        let response = self
            .http
            .post(&self.token_endpoint)
            .form(&form)
            .send()
            .await
            .map_err(failed)?;
        let status = response.status();
        if status == StatusCode::BAD_REQUEST {
            let refused: Option<ErrorResponse> = response.json().await.ok();
            return Err(match refused {
                Some(refused) if refused.error == "unauthorized_client" => {
                    TokenError::UnauthorizedClient
                }
                Some(refused) => TokenError::Failed(format!(
                    "the token endpoint refused the request: {}",
                    refused.error
                )),
                None => TokenError::Failed(format!("the token endpoint answered {status}")),
            });
        }
        let response: TokenResponse = response
            .error_for_status()
            .map_err(failed)?
            .json()
            .await
            .map_err(failed)?;
        if !response.token_type.eq_ignore_ascii_case("bearer") {
            return Err(TokenError::Failed(
                "the token endpoint issued a token that is not a bearer token".to_owned(),
            ));
        }
        Ok((Token(response.access_token), response.expires_in))
    }
}

/// The form parameters by which the client `client_id` authenticates to the authorization server
/// whose issuer identifier is `issuer` (`private_key_jwt`): `client_assertion_type` and a new
/// `client_assertion` signed by `signer`, as the module's documentation describes it, with a
/// `jti` of its own on each call.
///
/// # Errors
///
/// [`TokenError::Failed`] where the assertion cannot be made or signed.
pub async fn client_assertion(
    signer: &dyn Signer,
    issuer: &str,
    client_id: &str,
) -> Result<[(&'static str, String); 2], TokenError> {
    let issued_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(failed)?
        .as_secs();
    let claims = Claims {
        iss: client_id,
        sub: client_id,
        aud: issuer,
        iat: issued_at,
        exp: issued_at + ASSERTION_LIFETIME.as_secs(),
        jti: jti()?,
    };
    let claims = serde_json::to_value(&claims).map_err(failed)?;
    let assertion = signer.sign(ASSERTION_TYPE, &claims).await.map_err(failed)?;
    Ok([
        ("client_assertion_type", CLIENT_ASSERTION_TYPE.to_owned()),
        ("client_assertion", assertion),
    ])
}

/// A random identifier for one assertion, 128 bits in hexadecimal.
fn jti() -> Result<String, TokenError> {
    let mut bytes = [0_u8; 16];
    aws_lc_rs::rand::fill(&mut bytes)
        .map_err(|_| TokenError::Failed("no random bytes for the assertion".to_owned()))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn failed(error: impl fmt::Display) -> TokenError {
    TokenError::Failed(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(expires_in: Option<Duration>) -> Held {
        Held {
            token: Token("t".to_owned()),
            expires_at: expires_in.map(|lifetime| Instant::now() + lifetime),
        }
    }

    #[test]
    fn drops_expired_tokens_when_one_is_stored() {
        let mut tokens = HashMap::new();
        tokens.insert("old".to_owned(), held(Some(Duration::ZERO)));
        tokens.insert("near".to_owned(), held(Some(Duration::from_secs(2))));
        tokens.insert("fresh".to_owned(), held(Some(Duration::from_secs(600))));
        tokens.insert("unbounded".to_owned(), held(None));

        store(&mut tokens, Instant::now(), "new".to_owned(), held(None));

        let mut names: Vec<_> = tokens.keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["fresh", "new", "unbounded"]);
    }

    #[test]
    fn debug_shows_no_token() {
        assert_eq!(format!("{:?}", Token("secret".to_owned())), "Token(..)");
    }
}
