//! The signer of a key held in OpenBao Transit, logged in to by Kubernetes auth (ADR 0068).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::json;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::Mutex;

use crate::jwk::Key;
use crate::{Algorithm, JwkSet, MAX_AGE, Signer, SigningError, compact, signing_input};

/// How often a signer reads its key's versions again.
const REFRESH: Duration = Duration::from_secs(300);

/// How long a failed read of a key's versions is remembered, so that callers in that time are
/// answered without asking OpenBao again while it does not answer.
const FAILURE_MEMORY: Duration = Duration::from_secs(5);

/// How old a version is before it signs: the longest a verifier can hold a key set read before
/// it was published, which is the signer's refresh and the set's `max-age` together.
const PUBLICATION_DELAY: Duration = REFRESH.saturating_add(MAX_AGE);

/// The share of a login's lease after which it is renewed by logging in again.
const RENEW_AT: f64 = 0.75;

#[cfg(test)]
mod tests;

/// Where OpenBao is and how a pod logs in to it.
#[derive(Clone, Debug)]
pub struct TransitSettings {
    /// OpenBao's base URL, such as `https://openbao.openbao:8200`.
    pub address: String,
    /// The path the Transit engine is mounted at, such as `transit`.
    pub mount: String,
    /// The path the Kubernetes auth method is mounted at, such as `kubernetes`.
    pub auth_path: String,
    /// The Kubernetes auth role to log in as.
    pub role: String,
    /// The pod's projected ServiceAccount token, read again at each login.
    pub token_file: PathBuf,
}

/// A session with OpenBao, shared by the signers of every key: it logs in when it has no token
/// or its token's lease is nearly over, and again once when a call is refused.
pub struct Transit {
    http: reqwest::Client,
    settings: TransitSettings,
    token: Mutex<Option<Token>>,
}

struct Token {
    value: String,
    renew: Option<Instant>,
}

#[derive(Deserialize)]
struct Login {
    auth: LoginAuth,
}

#[derive(Deserialize)]
struct LoginAuth {
    client_token: String,
    lease_duration: u64,
}

#[derive(Deserialize)]
struct Response<T> {
    data: T,
}

#[derive(Deserialize)]
struct KeyData {
    keys: std::collections::BTreeMap<String, KeyVersion>,
}

#[derive(Deserialize)]
struct KeyVersion {
    public_key: String,
    creation_time: String,
}

#[derive(Deserialize)]
struct Signature {
    signature: String,
}

#[derive(Deserialize)]
struct Encrypted {
    ciphertext: String,
}

#[derive(Deserialize)]
struct Decrypted {
    plaintext: String,
}

impl Transit {
    /// A session with the OpenBao `settings` name, over `http`, which carries the CA and timeout
    /// the deployment chose.
    #[must_use]
    pub fn new(http: reqwest::Client, settings: TransitSettings) -> Arc<Self> {
        Arc::new(Self {
            http,
            settings,
            token: Mutex::new(None),
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/v1/{path}", self.settings.address.trim_end_matches('/'))
    }

    async fn login(&self) -> Result<Token, SigningError> {
        let jwt = tokio::fs::read_to_string(&self.settings.token_file)
            .await
            .map_err(|error| {
                SigningError::new(format!(
                    "the ServiceAccount token {} cannot be read: {error}",
                    self.settings.token_file.display()
                ))
            })?;
        let path = format!("auth/{}/login", self.settings.auth_path);
        let response = self
            .http
            .post(self.url(&path))
            .json(&json!({ "role": self.settings.role, "jwt": jwt.trim() }))
            .send()
            .await
            .map_err(|error| SigningError::new(format!("OpenBao {path}: {error}")))?;
        if !response.status().is_success() {
            return Err(SigningError::new(format!(
                "OpenBao {path} answered {} for the role {}",
                response.status(),
                self.settings.role
            )));
        }
        let login: Login = response
            .json()
            .await
            .map_err(|error| SigningError::new(format!("OpenBao {path}: {error}")))?;
        // A lease of zero never ends.
        let renew = (login.auth.lease_duration > 0).then(|| {
            Instant::now() + Duration::from_secs(login.auth.lease_duration).mul_f64(RENEW_AT)
        });
        Ok(Token {
            value: login.auth.client_token,
            renew,
        })
    }

    /// The token to call with: the one held while its lease lasts, else a new login's.
    async fn token(&self, fresh: bool) -> Result<String, SigningError> {
        let mut held = self.token.lock().await;
        let current = held
            .as_ref()
            .filter(|token| !fresh && token.renew.is_none_or(|renew| Instant::now() < renew));
        if let Some(token) = current {
            return Ok(token.value.clone());
        }
        let token = self.login().await?;
        let value = token.value.clone();
        *held = Some(token);
        Ok(value)
    }

    /// The `data` of a call to `path`, with `body` as a POST or else a GET; a call refused with
    /// 403 is made once more after a new login, since the token may have been revoked.
    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<T, SigningError> {
        self.call_or_refused(path, body).await?.ok_or_else(|| {
            SigningError::new(format!(
                "OpenBao {path} answered {}",
                StatusCode::BAD_REQUEST
            ))
        })
    }

    /// As [`Transit::call`], with `None` where OpenBao refuses the request itself with 400.
    async fn call_or_refused<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<Option<T>, SigningError> {
        let mut fresh = false;
        loop {
            let token = self.token(fresh).await?;
            let request = match body {
                Some(body) => self.http.post(self.url(path)).json(body),
                None => self.http.get(self.url(path)),
            };
            let response = request
                .header("X-Vault-Token", token)
                .send()
                .await
                .map_err(|error| SigningError::new(format!("OpenBao {path}: {error}")))?;
            let status = response.status();
            if status == StatusCode::FORBIDDEN && !fresh {
                fresh = true;
                continue;
            }
            if status == StatusCode::BAD_REQUEST {
                return Ok(None);
            }
            if !status.is_success() {
                return Err(SigningError::new(format!(
                    "OpenBao {path} answered {status}"
                )));
            }
            let response: Response<T> = response
                .json()
                .await
                .map_err(|error| SigningError::new(format!("OpenBao {path}: {error}")))?;
            return Ok(Some(response.data));
        }
    }

    /// `plaintext` encrypted under the Transit key `key`, as the ciphertext Transit answers
    /// (`vault:v<version>:...`), which names the version that decrypts it. Neither the plaintext
    /// nor the ciphertext appears in an error.
    ///
    /// # Errors
    ///
    /// [`SigningError`] where OpenBao cannot be reached or refuses.
    pub async fn encrypt(&self, key: &str, plaintext: &[u8]) -> Result<String, SigningError> {
        let path = format!("{}/encrypt/{key}", self.settings.mount);
        let body = json!({ "plaintext": STANDARD.encode(plaintext) });
        let data: Encrypted = self.call(&path, Some(&body)).await?;
        Ok(data.ciphertext)
    }

    /// The plaintext of `ciphertext`, which [`Transit::encrypt`] made under the Transit key `key`.
    /// Neither appears in an error.
    ///
    /// # Errors
    ///
    /// [`SigningError`] where OpenBao cannot be reached or refuses, as it does a ciphertext of
    /// another key, and where its answer is not base64.
    pub async fn decrypt(&self, key: &str, ciphertext: &str) -> Result<Vec<u8>, SigningError> {
        self.open(key, ciphertext).await?.ok_or_else(|| {
            SigningError::new(format!(
                "OpenBao {}/decrypt/{key} answered {}",
                self.settings.mount,
                StatusCode::BAD_REQUEST
            ))
        })
    }

    /// The plaintext of `ciphertext` as [`Transit::decrypt`] gives it, or `None` where OpenBao
    /// refuses the ciphertext itself with 400, as it does one of another key, one changed, or
    /// one of a version no longer kept. Neither text appears in an error.
    ///
    /// # Errors
    ///
    /// [`SigningError`] where OpenBao cannot be reached or fails otherwise, and where its answer
    /// is not base64.
    pub async fn open(&self, key: &str, ciphertext: &str) -> Result<Option<Vec<u8>>, SigningError> {
        let path = format!("{}/decrypt/{key}", self.settings.mount);
        let body = json!({ "ciphertext": ciphertext });
        let Some(data) = self
            .call_or_refused::<Decrypted>(&path, Some(&body))
            .await?
        else {
            return Ok(None);
        };
        STANDARD
            .decode(data.plaintext)
            .map(Some)
            .map_err(|_| SigningError::new(format!("OpenBao {path} answered no base64 plaintext")))
    }
}

/// Signs with a Transit key, with the newest version that is already published, and publishes
/// the newest two.
pub struct TransitSigner {
    transit: Arc<Transit>,
    key: String,
    refresh: Duration,
    failure_memory: Duration,
    versions: Mutex<Held>,
}

/// What the signer holds of its key.
#[derive(Default)]
struct Held {
    /// The versions of the last read that succeeded.
    last: Option<Versions>,
    /// When the last read failed and why, none once a read succeeds.
    failed: Option<(Instant, SigningError)>,
}

/// The newest two versions of the key, the newest first, as last read.
struct Versions {
    read: Instant,
    versions: Vec<Version>,
}

#[derive(Clone)]
struct Version {
    number: u64,
    created: SystemTime,
    key: Key,
}

impl TransitSigner {
    /// The signer of the Transit key named `key`, through `transit`.
    #[must_use]
    pub fn new(transit: Arc<Transit>, key: impl Into<String>) -> Self {
        Self {
            transit,
            key: key.into(),
            refresh: REFRESH,
            failure_memory: FAILURE_MEMORY,
            versions: Mutex::default(),
        }
    }

    /// The key's versions, read again once the last read is older than the refresh; where the
    /// read fails, the last versions read, and no read is tried while the failure is remembered.
    async fn versions(&self) -> Result<Vec<Version>, SigningError> {
        let mut held = self.versions.lock().await;
        if let Some(last) = held
            .last
            .as_ref()
            .filter(|last| last.read.elapsed() < self.refresh)
        {
            return Ok(last.versions.clone());
        }
        let remembered = held
            .failed
            .as_ref()
            .filter(|(failed, _)| failed.elapsed() < self.failure_memory)
            .map(|(_, error)| error.clone());
        let error = match remembered {
            Some(error) => error,
            None => match self.read().await {
                Ok(versions) => {
                    *held = Held {
                        last: Some(Versions {
                            read: Instant::now(),
                            versions: versions.clone(),
                        }),
                        failed: None,
                    };
                    return Ok(versions);
                }
                Err(error) => {
                    held.failed = Some((Instant::now(), error.clone()));
                    error
                }
            },
        };
        held.last
            .as_ref()
            .map(|last| last.versions.clone())
            .ok_or(error)
    }

    async fn read(&self) -> Result<Vec<Version>, SigningError> {
        let path = format!("{}/keys/{}", self.transit.settings.mount, self.key);
        let data: KeyData = self.transit.call(&path, None).await?;
        let mut versions = data
            .keys
            .into_iter()
            .map(|(number, version)| self.version(&number, &version))
            .collect::<Result<Vec<_>, _>>()?;
        versions.sort_by_key(|version| std::cmp::Reverse(version.number));
        versions.truncate(2);
        if versions.is_empty() {
            return Err(SigningError::new(format!(
                "the Transit key {} has no version",
                self.key
            )));
        }
        Ok(versions)
    }

    fn version(&self, number: &str, version: &KeyVersion) -> Result<Version, SigningError> {
        let invalid = |what: &str| {
            SigningError::new(format!(
                "the Transit key {} version {number}: {what}",
                self.key
            ))
        };
        let parsed = number
            .parse()
            .map_err(|_| invalid("not a version number"))?;
        let created = OffsetDateTime::parse(&version.creation_time, &Rfc3339)
            .map_err(|_| invalid("its creation time is not RFC 3339"))?;
        let block =
            pem::parse(&version.public_key).map_err(|_| invalid("its public key is not PEM"))?;
        let key =
            Key::from_spki(block.contents(), None).map_err(|error| invalid(&error.to_string()))?;
        Ok(Version {
            number: parsed,
            created: created.into(),
            key,
        })
    }

    /// The version that signs: the newest once it is older than the publication delay, else the
    /// one before it, or the only one.
    fn signing(versions: &[Version], now: SystemTime) -> Option<&Version> {
        let newest = versions.first()?;
        let published = now
            .duration_since(newest.created)
            .is_ok_and(|age| age >= PUBLICATION_DELAY);
        if published {
            Some(newest)
        } else {
            versions.get(1).or(Some(newest))
        }
    }
}

#[async_trait::async_trait]
impl Signer for TransitSigner {
    async fn sign(&self, typ: &str, claims: &serde_json::Value) -> Result<String, SigningError> {
        let versions = self.versions().await?;
        let version = Self::signing(&versions, SystemTime::now()).ok_or_else(|| {
            SigningError::new(format!("the Transit key {} has no version", self.key))
        })?;
        let input = signing_input(version.key.algorithm, version.key.kid(), typ, claims)?;
        let input_b64 = STANDARD.encode(input.as_bytes());
        // Transit signs RSA with PSS and ECDSA in ASN.1 unless told otherwise; a JWS wants
        // PKCS#1 v1.5 and the fixed-width form.
        let body = match version.key.algorithm {
            Algorithm::Rs256 => json!({
                "input": input_b64,
                "key_version": version.number,
                "hash_algorithm": "sha2-256",
                "signature_algorithm": "pkcs1v15",
            }),
            Algorithm::Es256 => json!({
                "input": input_b64,
                "key_version": version.number,
                "hash_algorithm": "sha2-256",
                "marshaling_algorithm": "jws",
            }),
        };
        let path = format!("{}/sign/{}", self.transit.settings.mount, self.key);
        let signed: Signature = self.transit.call(&path, Some(&body)).await?;
        let encoded = signed
            .signature
            .strip_prefix(&format!("vault:v{}:", version.number))
            .ok_or_else(|| {
                SigningError::new(format!(
                    "the Transit key {} signed with a version other than {}",
                    self.key, version.number
                ))
            })?;
        let signature = URL_SAFE_NO_PAD
            .decode(encoded)
            .or_else(|_| STANDARD.decode(encoded))
            .map_err(|_| {
                SigningError::new(format!(
                    "the Transit key {} signature is not base64",
                    self.key
                ))
            })?;
        version.key.verify(input.as_bytes(), &signature)?;
        Ok(compact(&input, &signature))
    }

    async fn public_keys(&self) -> Result<JwkSet, SigningError> {
        Ok(JwkSet {
            keys: self
                .versions()
                .await?
                .into_iter()
                .map(|version| version.key.jwk)
                .collect(),
        })
    }
}
