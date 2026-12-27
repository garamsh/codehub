//! The web role as an OpenID Connect client of the issuer (ADR 0127): the issuer's discovery
//! document and keys, the authorisation request, the token endpoint's grants, revocation, and the
//! verification of the tokens it answers.

use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use adapter_http::{NotReady, Readiness};
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use jwt_signer::Signer;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// The signature algorithms a token may use; `none` and the HMAC family are refused before a key
/// is looked up.
const ALGORITHMS: [Algorithm; 4] = [
    Algorithm::RS256,
    Algorithm::PS256,
    Algorithm::ES256,
    Algorithm::EdDSA,
];

/// Seconds a token is still taken after its `exp`, for clock skew.
const LEEWAY_SECONDS: u64 = 60;

/// How often the discovery document and the keys are read again while the role runs.
const REREAD: Duration = Duration::from_secs(300);

/// How long the role waits before reading them again after a failed read.
const RETRY: Duration = Duration::from_secs(5);

/// The least time between two reads a token naming an unknown key starts.
const MIN_REREAD: Duration = Duration::from_secs(30);

/// The client the role is at the issuer, as its settings give it.
pub(crate) struct Registration {
    /// The issuer identifier.
    pub(crate) issuer: String,
    pub(crate) client_id: String,
    /// The role's public origin's `/auth/callback`.
    pub(crate) redirect_uri: String,
    pub(crate) scope: String,
    /// The `resource` of the authorisation request (RFC 8707), none where it is not sent.
    pub(crate) resource: Option<String>,
    /// codehub's audience.
    pub(crate) audience: String,
    /// What signs the client's assertions (`private_key_jwt`), none for a public client.
    pub(crate) signer: Option<Arc<dyn Signer>>,
}

/// What the issuer's discovery document names, with its keys.
struct Metadata {
    authorization_endpoint: String,
    token_endpoint: String,
    revocation_endpoint: Option<String>,
    keys: JwkSet,
    read_at: Instant,
}

#[derive(Deserialize)]
struct DiscoveryDocument {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    revocation_endpoint: Option<String>,
}

/// What the token endpoint answers a grant.
#[derive(Deserialize)]
pub(super) struct Tokens {
    pub(super) access_token: String,
    pub(super) refresh_token: Option<String>,
    pub(super) id_token: Option<String>,
}

/// The token endpoint's error answer (RFC 6749 §5.2).
#[derive(Deserialize)]
struct ErrorAnswer {
    error: String,
}

/// Why the token endpoint gave no tokens.
#[derive(Debug)]
pub(super) enum GrantError {
    /// It refused the grant: the code or refresh token is not one it takes.
    Refused,
    /// It could not be reached, refused the client rather than the grant, or answered neither
    /// tokens nor a refusal.
    Unavailable(String),
}

/// The claims of an ID token the role reads.
#[derive(Deserialize)]
pub(super) struct IdClaims {
    sub: String,
    nonce: Option<String>,
    name: Option<String>,
    preferred_username: Option<String>,
    email: Option<String>,
}

impl IdClaims {
    /// The name the top bar shows: `name`, else `preferred_username`, else `email`, else `sub`.
    pub(super) fn display_name(self) -> String {
        [self.name, self.preferred_username, self.email]
            .into_iter()
            .flatten()
            .find(|name| !name.is_empty())
            .unwrap_or(self.sub)
    }
}

/// The claims of an access token the role reads.
#[derive(Deserialize)]
struct AccessClaims {
    exp: i64,
    aud: Value,
}

/// The issuer, as the web role speaks to it.
pub(crate) struct IssuerClient {
    http: reqwest::Client,
    registration: Registration,
    metadata: RwLock<Option<Arc<Metadata>>>,
}

impl IssuerClient {
    pub(crate) fn new(http: reqwest::Client, registration: Registration) -> Self {
        Self {
            http,
            registration,
            metadata: RwLock::new(None),
        }
    }

    /// What signs the client's assertions, none for a public client.
    pub(super) fn signer(&self) -> Option<&dyn Signer> {
        self.registration.signer.as_deref()
    }

    fn metadata(&self) -> Option<Arc<Metadata>> {
        self.metadata
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Reads the discovery document and the keys it names, and keeps them.
    pub(super) async fn read(&self) -> Result<(), String> {
        let issuer = &self.registration.issuer;
        let url = format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        );
        let document: DiscoveryDocument = get_json(&self.http, &url).await?;
        if &document.issuer != issuer {
            return Err(format!(
                "the discovery document names the issuer {}, not {issuer}",
                document.issuer
            ));
        }
        let keys = get_json(&self.http, &document.jwks_uri).await?;
        *self
            .metadata
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(Metadata {
            authorization_endpoint: document.authorization_endpoint,
            token_endpoint: document.token_endpoint,
            revocation_endpoint: document.revocation_endpoint,
            keys,
            read_at: Instant::now(),
        }));
        Ok(())
    }

    /// Reads the discovery document until it has been read once, then again every [`REREAD`],
    /// for as long as the role runs.
    pub(crate) async fn discover_while_running(self: Arc<Self>) {
        loop {
            let pause = match self.read().await {
                Ok(()) => REREAD,
                Err(error) => {
                    tracing::warn!(%error, "reading the issuer's discovery document failed");
                    if self.metadata().is_some() {
                        REREAD
                    } else {
                        RETRY
                    }
                }
            };
            tokio::time::sleep(pause).await;
        }
    }

    /// The URL of the authorisation request for a sign-in of `state`, `nonce` and the PKCE
    /// `challenge`; none until the discovery document has been read.
    pub(super) fn authorisation_url(
        &self,
        state: &str,
        nonce: &str,
        challenge: &str,
    ) -> Option<String> {
        let metadata = self.metadata()?;
        let mut url = reqwest::Url::parse(&metadata.authorization_endpoint).ok()?;
        let registration = &self.registration;
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("response_type", "code")
                .append_pair("client_id", &registration.client_id)
                .append_pair("redirect_uri", &registration.redirect_uri)
                .append_pair("scope", &registration.scope)
                .append_pair("state", state)
                .append_pair("nonce", nonce)
                .append_pair("code_challenge", challenge)
                .append_pair("code_challenge_method", "S256");
            if let Some(resource) = &registration.resource {
                query.append_pair("resource", resource);
            }
        }
        Some(url.into())
    }

    /// The tokens the code `code` of a sign-in with the PKCE `verifier` is redeemed for.
    pub(super) async fn redeem(&self, code: &str, verifier: &str) -> Result<Tokens, GrantError> {
        self.grant(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", &self.registration.redirect_uri),
            ("code_verifier", verifier),
        ])
        .await
    }

    /// The tokens `refresh_token` is used once for.
    pub(super) async fn refresh(&self, refresh_token: &str) -> Result<Tokens, GrantError> {
        self.grant(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ])
        .await
    }

    /// `fields` with the parameters that authenticate the client: its `client_id`, and, where it
    /// signs, a new assertion for this one request.
    async fn authenticated(
        &self,
        fields: &[(&str, &str)],
    ) -> Result<Vec<(String, String)>, String> {
        let registration = &self.registration;
        let mut form: Vec<(String, String)> = fields
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        form.push(("client_id".to_owned(), registration.client_id.clone()));
        if let Some(signer) = &registration.signer {
            let assertion = oauth_client::client_assertion(
                signer.as_ref(),
                &registration.issuer,
                &registration.client_id,
            )
            .await
            .map_err(|error| error.to_string())?;
            form.extend(
                assertion
                    .into_iter()
                    .map(|(name, value)| (name.to_owned(), value)),
            );
        }
        Ok(form)
    }

    async fn grant(&self, fields: &[(&str, &str)]) -> Result<Tokens, GrantError> {
        let metadata = self
            .metadata()
            .ok_or_else(|| GrantError::Unavailable("the issuer has not been read".to_owned()))?;
        let form = self
            .authenticated(fields)
            .await
            .map_err(GrantError::Unavailable)?;
        let response = self
            .http
            .post(&metadata.token_endpoint)
            .form(&form)
            .send()
            .await
            .map_err(|error| GrantError::Unavailable(error.without_url().to_string()))?;
        let status = response.status();
        if status.is_success() {
            return response
                .json()
                .await
                .map_err(|error| GrantError::Unavailable(error.without_url().to_string()));
        }
        if matches!(status.as_u16(), 400 | 401) {
            // A client the issuer does not take, by a key not registered or a wrong clock, says
            // nothing about the person's grant.
            let answer = response.json::<ErrorAnswer>().await;
            if answer.is_ok_and(|answer| answer.error == "invalid_client") {
                return Err(GrantError::Unavailable(format!(
                    "the token endpoint answered {status} invalid_client"
                )));
            }
            return Err(GrantError::Refused);
        }
        Err(GrantError::Unavailable(format!(
            "the token endpoint answered {status}"
        )))
    }

    /// Revokes `refresh_token` at the issuer (RFC 7009) where its discovery document names a
    /// revocation endpoint; a failure is logged, since signing out goes on without it.
    pub(super) async fn revoke(&self, refresh_token: &str) {
        let Some(endpoint) = self
            .metadata()
            .and_then(|metadata| metadata.revocation_endpoint.clone())
        else {
            return;
        };
        let form = match self
            .authenticated(&[
                ("token", refresh_token),
                ("token_type_hint", "refresh_token"),
            ])
            .await
        {
            Ok(form) => form,
            Err(error) => {
                tracing::warn!(%error, "signing the assertion to revoke a refresh token failed");
                return;
            }
        };
        let revoked = self
            .http
            .post(endpoint)
            .form(&form)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status);
        if let Err(error) = revoked {
            tracing::warn!(error = %error.without_url(), "revoking a refresh token failed");
        }
    }

    /// The claims of `token`, an ID token of the issuer for this client carrying `nonce`.
    pub(super) async fn verify_id_token(&self, token: &str, nonce: &str) -> Option<IdClaims> {
        let claims: IdClaims = self.verify(token, &self.registration.client_id).await?;
        (claims.nonce.as_deref() == Some(nonce)).then_some(claims)
    }

    /// The `exp` of `token`, a JWT access token of the issuer whose audience is codehub's alone.
    pub(super) async fn verify_access_token(&self, token: &str) -> Option<i64> {
        let audience = &self.registration.audience;
        let claims: AccessClaims = self.verify(token, audience).await?;
        let alone = match &claims.aud {
            Value::String(aud) => aud == audience,
            Value::Array(auds) => {
                matches!(auds.as_slice(), [Value::String(aud)] if aud == audience)
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::Object(_) => false,
        };
        alone.then_some(claims.exp)
    }

    /// The claims of `token` where it is a JWT signed by one of the issuer's keys, its `iss` the
    /// issuer, its `aud` holding `audience` and its `exp` not passed; the keys are read again
    /// once where the token names a key they lack.
    async fn verify<T: DeserializeOwned>(&self, token: &str, audience: &str) -> Option<T> {
        let header = decode_header(token).ok()?;
        if !ALGORITHMS.contains(&header.alg) {
            return None;
        }
        let kid = header.kid?;
        let mut metadata = self.metadata()?;
        if metadata.keys.find(&kid).is_none() && metadata.read_at.elapsed() >= MIN_REREAD {
            if let Err(error) = self.read().await {
                tracing::warn!(%error, "reading the issuer's keys again failed");
            }
            metadata = self.metadata()?;
        }
        let key = DecodingKey::from_jwk(metadata.keys.find(&kid)?).ok()?;
        let mut validation = Validation::new(header.alg);
        validation.leeway = LEEWAY_SECONDS;
        validation.set_issuer(&[&self.registration.issuer]);
        validation.set_audience(&[audience]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        decode::<T>(token, &key, &validation)
            .ok()
            .map(|data| data.claims)
    }
}

async fn get_json<T: DeserializeOwned>(http: &reqwest::Client, url: &str) -> Result<T, String> {
    let fail = |error: reqwest::Error| format!("{url}: {}", error.without_url());
    let response = http.get(url).send().await.map_err(fail)?;
    response
        .error_for_status()
        .map_err(fail)?
        .json()
        .await
        .map_err(fail)
}

/// The web role is ready once the issuer's discovery document has been read.
pub(crate) struct Ready(pub(crate) Arc<IssuerClient>);

#[async_trait::async_trait]
impl Readiness for Ready {
    async fn check(&self) -> Result<(), NotReady> {
        self.0.metadata().map(|_| ()).ok_or(NotReady(
            "the issuer's discovery document has not been read",
        ))
    }
}
