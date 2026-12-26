use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use app::domain::organisation::actor::{Act, ActEntry};
use app::domain::organisation::credential::Credential;
use app::domain::organisation::delegation::{Binding, CLOCK_SKEW, Scope, TokenTerms};
use app::domain::organisation::principal::Identity;
use app::port::driven::organisation::identity_verification::{
    IdentityError, IdentityVerification, Verified,
};
use futures_util::future::{BoxFuture, FutureExt, Shared};
use jsonwebtoken::jwk::{Jwk, JwkSet};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// The signature algorithms a token may use. Everything else, `none` and the HMAC family
/// included, is rejected before a key is looked up.
const ALGORITHMS: [Algorithm; 3] = [Algorithm::RS256, Algorithm::PS256, Algorithm::ES256];

/// Seconds a token is still accepted after its `exp` (and before its `nbf`), for clock skew.
const LEEWAY_SECONDS: u64 = CLOCK_SKEW;

/// Identity verification of OIDC access tokens. Discovery and the key set are fetched on first
/// use, cached, and fetched again when a token names a key id the cache lacks. One fetch runs at a
/// time, and a token that finds no key meanwhile waits for it.
pub struct OidcIdentityVerification {
    http: reqwest::Client,
    issuer: String,
    audience: String,
    validation: Validation,
    min_refetch_interval: Duration,
    keys: Arc<Mutex<Keys>>,
}

#[derive(Default)]
struct Keys {
    /// When the last fetch finished, whether it succeeded or not.
    fetched_at: Option<Instant>,
    jwks_uri: Option<String>,
    set: JwkSet,
    fetching: Option<Fetch>,
}

/// A key-set fetch in flight, which every verification waiting for it polls.
type Fetch = Shared<BoxFuture<'static, Result<(), IdentityError>>>;

struct FetchedKeys {
    jwks_uri: String,
    set: JwkSet,
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    jwks_uri: String,
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    sub: String,
    /// The party acting for `sub` (RFC 8693 §4.1), read whatever its shape so that a malformed
    /// one is refused rather than taken for none.
    #[serde(default, deserialize_with = "present")]
    act: Option<Value>,
    /// The device the token was obtained for (RFC 8693 §4.3), recorded where it is a string.
    #[serde(default)]
    client_id: Option<Value>,
    /// The workspace or run the token was obtained for, recorded where it is a string. Read
    /// whatever its shape, since a token that carries it without `act` is refused.
    #[serde(default, deserialize_with = "present")]
    bot_run: Option<Value>,
    /// The audiences, read to tell codehub's one audience from several (ADR 0102); `Validation`
    /// has checked that codehub's is among them.
    #[serde(default)]
    aud: Option<Value>,
    #[serde(default)]
    iat: Option<Value>,
    #[serde(default)]
    exp: Option<Value>,
    #[serde(default)]
    scope: Option<Value>,
    /// The key the token is bound to (RFC 7800), read whatever its shape so that a malformed one
    /// is refused rather than taken for none.
    #[serde(default, deserialize_with = "present")]
    cnf: Option<Value>,
}

/// A claim that is present, `null` included, as `Some`; an absent one takes the default, `None`.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// The text of a claim that is a string; any other claim is not recorded.
fn text(claim: Option<Value>) -> Option<String> {
    match claim {
        Some(Value::String(text)) => Some(text),
        _ => None,
    }
}

/// The key `cnf` binds a token to: a string `jkt` (RFC 9449) or a string `x5t#S256` (RFC 8705),
/// one and not both. Anything else is a `cnf` no request can prove, and its token is rejected.
fn binding(cnf: &Value) -> Result<Binding, IdentityError> {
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

/// What `claims` say of the token's audience, life, scope and binding.
fn terms(claims: &Claims, audience: &str) -> Result<TokenTerms, IdentityError> {
    Ok(TokenTerms {
        sole_audience: claims.aud.as_ref().and_then(Value::as_str) == Some(audience),
        issued_at: claims.iat.as_ref().and_then(Value::as_u64),
        expires_at: claims.exp.as_ref().and_then(Value::as_u64),
        scope: claims
            .scope
            .as_ref()
            .and_then(Value::as_str)
            .map(Scope::parse),
        binding: claims.cnf.as_ref().map(binding).transpose()?,
    })
}

/// The `act` objects of `act`, outermost first: each an object with a string `sub` and, where it
/// names one, a string `iss` (ADR 0101). Anything else is a malformed `act`, and its token is
/// rejected.
fn act_entries(act: &Value) -> Result<Vec<ActEntry<'_>>, IdentityError> {
    let mut entries = Vec::new();
    let mut next = Some(act);
    while let Some(claim) = next {
        let object = claim.as_object().ok_or(IdentityError::Rejected)?;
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

impl OidcIdentityVerification {
    /// A verifier for tokens `issuer` issued for `audience`. The key set is fetched again for an
    /// unknown key id at most once per `min_refetch_interval`.
    ///
    /// # Errors
    ///
    /// [`IdentityError::Backend`] where the HTTP client cannot be built.
    pub fn new(
        issuer: &str,
        audience: &str,
        min_refetch_interval: Duration,
        timeout: Duration,
    ) -> Result<Self, IdentityError> {
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(backend)?;
        let mut validation = Validation::new(Algorithm::RS256);
        validation.leeway = LEEWAY_SECONDS;
        validation.validate_nbf = true;
        validation.set_issuer(&[issuer]);
        validation.set_audience(&[audience]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        Ok(Self {
            http,
            issuer: issuer.to_owned(),
            audience: audience.to_owned(),
            validation,
            min_refetch_interval,
            keys: Arc::default(),
        })
    }

    fn cached_key(&self, key_id: &str) -> Option<Jwk> {
        lock(&self.keys).set.find(key_id).cloned()
    }

    /// The fetch to wait for before looking `key_id` up, started here when none is in flight;
    /// none where the key is cached. Rejects an unknown key id when a fetch finished too recently
    /// to fetch again.
    fn fetch_to_await(&self, key_id: &str) -> Result<Option<Fetch>, IdentityError> {
        let mut state = lock(&self.keys);
        if state.set.find(key_id).is_some() {
            return Ok(None);
        }
        if let Some(fetch) = &state.fetching {
            return Ok(Some(fetch.clone()));
        }
        if state
            .fetched_at
            .is_some_and(|at| at.elapsed() < self.min_refetch_interval)
        {
            return Err(IdentityError::Rejected);
        }
        let fetch = self.fetch(state.jwks_uri.clone());
        state.fetching = Some(fetch.clone());
        Ok(Some(fetch))
    }

    /// A fetch that, when it finishes, stores its outcome and its finish time and ends itself.
    /// It holds the state weakly, so a fetch no verification polls does not keep it alive.
    fn fetch(&self, known_uri: Option<String>) -> Fetch {
        let (http, issuer) = (self.http.clone(), self.issuer.clone());
        let keys = Arc::downgrade(&self.keys);
        async move {
            let fetched = fetch_keys(&http, &issuer, known_uri).await;
            let Some(keys) = keys.upgrade() else {
                return fetched.map(|_| ());
            };
            let mut state = lock(&keys);
            state.fetched_at = Some(Instant::now());
            state.fetching = None;
            fetched.map(|fetched| {
                state.jwks_uri = Some(fetched.jwks_uri);
                state.set = fetched.set;
            })
        }
        .boxed()
        .shared()
    }
}

/// Discovers the key set's location unless `known_uri` has it, then fetches the key set.
async fn fetch_keys(
    http: &reqwest::Client,
    issuer: &str,
    known_uri: Option<String>,
) -> Result<FetchedKeys, IdentityError> {
    let jwks_uri = match known_uri {
        Some(uri) => uri,
        None => {
            let url = format!(
                "{}/.well-known/openid-configuration",
                issuer.trim_end_matches('/')
            );
            let discovery: Discovery = get_json(http, &url).await?;
            if discovery.issuer != issuer {
                return Err(IdentityError::Backend(format!(
                    "discovery names issuer {}, not {issuer}",
                    discovery.issuer
                )));
            }
            discovery.jwks_uri
        }
    };
    let set = get_json(http, &jwks_uri).await?;
    Ok(FetchedKeys { jwks_uri, set })
}

async fn get_json<T: DeserializeOwned>(
    http: &reqwest::Client,
    url: &str,
) -> Result<T, IdentityError> {
    let response = http.get(url).send().await.map_err(backend)?;
    let response = response.error_for_status().map_err(backend)?;
    response.json().await.map_err(backend)
}

#[async_trait::async_trait]
impl IdentityVerification for OidcIdentityVerification {
    async fn verify(&self, credential: &Credential) -> Result<Verified, IdentityError> {
        let token = credential.as_str();
        let header = decode_header(token).map_err(|_| IdentityError::Rejected)?;
        if !ALGORITHMS.contains(&header.alg) {
            return Err(IdentityError::Rejected);
        }
        let key_id = header.kid.ok_or(IdentityError::Rejected)?;
        if let Some(fetch) = self.fetch_to_await(&key_id)? {
            fetch.await?;
        }
        let jwk = self.cached_key(&key_id).ok_or(IdentityError::Rejected)?;
        let key = DecodingKey::from_jwk(&jwk).map_err(|_| IdentityError::Rejected)?;
        // `decode` takes one algorithm family per validation, so the token's own algorithm,
        // already checked against the allow-list, is the only one it is given.
        let mut validation = self.validation.clone();
        validation.algorithms = vec![header.alg];
        let claims = decode::<Claims>(token, &key, &validation)
            .map_err(|_| IdentityError::Rejected)?
            .claims;
        let identity =
            Identity::new(&claims.iss, &claims.sub).map_err(|_| IdentityError::Rejected)?;
        let token_terms = terms(&claims, &self.audience)?;
        let act = match &claims.act {
            // A `bot_run` names a bot's run, so a token carrying one without `act` would be taken
            // for its owner's own call, with the owner's whole authority (ADR 0102).
            None if claims.bot_run.is_some() => return Err(IdentityError::Rejected),
            None => None,
            Some(act) => Act::from_entries(
                &claims.iss,
                act_entries(act)?,
                text(claims.client_id),
                text(claims.bot_run),
            )
            .map_err(|_| IdentityError::Rejected)?
            .map(|act| {
                token_terms
                    .delegation(unix_now())
                    .map(|delegation| act.delegated(delegation))
                    .map_err(|_| IdentityError::Rejected)
            })
            .transpose()?,
        };
        Ok(Verified {
            identity,
            act,
            binding: token_terms.binding,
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

/// Locks `state`; every write replaces a field whole, so a panic while it was held leaves nothing
/// half-applied.
fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}
