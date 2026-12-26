//! The two cookies the web role sets, sealed so that the browser holds them without reading them
//! (ADR 0127): the session, which holds the person's tokens, and the sign-in in progress, which
//! holds its `state`, `nonce` and PKCE verifier.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use axum::http::{HeaderMap, HeaderValue, header};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use jwt_signer::Transit;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// The session cookie's name.
pub(super) const SESSION_COOKIE: &str = "__Host-codehub";

/// The cookie of a sign-in in progress.
pub(super) const LOGIN_COOKIE: &str = "__Host-codehub-login";

/// How long a sign-in may take, in seconds, from `/auth/login` to `/auth/callback`.
pub(super) const LOGIN_LIFETIME: i64 = 600;

/// The first byte of a cookie sealed under a key file: the nonce, then the ciphertext and its tag
/// follow.
const FILE_FORM: u8 = 1;

/// The first byte of a cookie sealed under Transit: Transit's ciphertext, as text, follows.
const TRANSIT_FORM: u8 = 2;

/// The key's length in bytes.
const KEY_BYTES: usize = 32;

/// The most bytes a cookie, its name and value, may take: what browsers keep of one.
pub(super) const MAX_COOKIE_BYTES: usize = 4096;

/// The most sessions a server keeps open under Transit.
const CACHE_LIMIT: usize = 10_000;

/// A person's session: what the session cookie holds.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Session {
    /// The access token, a JWT whose audience is codehub's alone.
    pub(super) access_token: String,
    /// The access token's `exp`.
    pub(super) expires_at: i64,
    /// The refresh token, where the issuer gave one.
    pub(super) refresh_token: Option<String>,
    /// The name the top bar shows.
    pub(super) name: String,
    /// When the session ends, in seconds since the epoch.
    pub(super) ends_at: i64,
}

/// A sign-in in progress: what the sign-in cookie holds.
#[derive(Serialize, Deserialize)]
pub(super) struct Login {
    pub(super) state: String,
    pub(super) nonce: String,
    pub(super) verifier: String,
    /// The path the person is sent back to once signed in.
    pub(super) return_to: String,
    /// When the sign-in started, in seconds since the epoch.
    pub(super) started_at: i64,
}

/// Why a cookie was not opened.
#[derive(Debug)]
pub(super) enum Unsealed {
    /// It is not one this role sealed, under this key, with this name.
    Unopened,
    /// The sealer could not be reached.
    Unavailable(String),
}

/// What seals the cookies.
pub(super) enum Sealer {
    /// AES-256-GCM under a key read from a file, the cookie's name as associated data.
    File(LessSafeKey),
    /// A Transit key, the cookie's name encrypted ahead of its content.
    Transit { transit: Arc<Transit>, key: String },
}

impl Sealer {
    /// The sealer of the key whose standard base64 form the file at `path` holds.
    ///
    /// # Errors
    ///
    /// A description, which holds none of the file's content, where the file cannot be read or
    /// does not hold the base64 form of 32 bytes.
    pub(super) fn read_key_file(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("the web key file {}: {error}", path.display()))?;
        Self::from_key_text(&text).map_err(|error| format!("{}: {error}", path.display()))
    }

    /// The sealer of the key whose standard base64 form is `text`.
    pub(super) fn from_key_text(text: &str) -> Result<Self, String> {
        let bytes = STANDARD
            .decode(text.trim())
            .ok()
            .filter(|bytes| bytes.len() == KEY_BYTES)
            .ok_or_else(|| "the web key is not the base64 form of 32 bytes".to_owned())?;
        let key = UnboundKey::new(&AES_256_GCM, &bytes)
            .map_err(|_| "the web key is not an AES-256 key".to_owned())?;
        Ok(Self::File(LessSafeKey::new(key)))
    }

    /// `plaintext` sealed as the cookie `name`'s value.
    async fn seal(&self, name: &str, plaintext: &[u8]) -> Result<String, String> {
        let sealed = match self {
            Self::File(key) => {
                let mut nonce = [0_u8; NONCE_LEN];
                aws_lc_rs::rand::fill(&mut nonce)
                    .map_err(|_| "no random bytes for a nonce".to_owned())?;
                let mut in_out = plaintext.to_vec();
                key.seal_in_place_append_tag(
                    Nonce::assume_unique_for_key(nonce),
                    Aad::from(name.as_bytes()),
                    &mut in_out,
                )
                .map_err(|_| "AES-256-GCM refused to seal".to_owned())?;
                let mut sealed = vec![FILE_FORM];
                sealed.extend_from_slice(&nonce);
                sealed.extend_from_slice(&in_out);
                sealed
            }
            Self::Transit { transit, key } => {
                let ciphertext = transit
                    .encrypt(key, &named(name, plaintext))
                    .await
                    .map_err(|error| error.to_string())?;
                let mut sealed = vec![TRANSIT_FORM];
                sealed.extend_from_slice(ciphertext.as_bytes());
                sealed
            }
        };
        Ok(URL_SAFE_NO_PAD.encode(sealed))
    }

    /// The plaintext of the cookie `name`'s `value`.
    async fn open(&self, name: &str, value: &str) -> Result<Vec<u8>, Unsealed> {
        let sealed = URL_SAFE_NO_PAD
            .decode(value)
            .map_err(|_| Unsealed::Unopened)?;
        let (&form, rest) = sealed.split_first().ok_or(Unsealed::Unopened)?;
        match self {
            Self::File(key) if form == FILE_FORM => {
                let nonce = rest
                    .get(..NONCE_LEN)
                    .and_then(|nonce| <[u8; NONCE_LEN]>::try_from(nonce).ok())
                    .ok_or(Unsealed::Unopened)?;
                let mut in_out = rest.get(NONCE_LEN..).ok_or(Unsealed::Unopened)?.to_vec();
                let clear = key
                    .open_in_place(
                        Nonce::assume_unique_for_key(nonce),
                        Aad::from(name.as_bytes()),
                        &mut in_out,
                    )
                    .map_err(|_| Unsealed::Unopened)?;
                Ok(clear.to_vec())
            }
            Self::Transit { transit, key } if form == TRANSIT_FORM => {
                let ciphertext = std::str::from_utf8(rest).map_err(|_| Unsealed::Unopened)?;
                let plaintext = transit
                    .open(key, ciphertext)
                    .await
                    .map_err(|error| Unsealed::Unavailable(error.to_string()))?
                    .ok_or(Unsealed::Unopened)?;
                plaintext
                    .strip_prefix(named(name, b"").as_slice())
                    .map(<[u8]>::to_vec)
                    .ok_or(Unsealed::Unopened)
            }
            Self::File(_) | Self::Transit { .. } => Err(Unsealed::Unopened),
        }
    }

    const fn is_transit(&self) -> bool {
        matches!(self, Self::Transit { .. })
    }
}

/// `content` with the cookie's name, and its length, ahead of it.
fn named(name: &str, content: &[u8]) -> Vec<u8> {
    let name = name.as_bytes();
    // A cookie's name here is one of two constants, each shorter than 255 bytes.
    let mut named = vec![u8::try_from(name.len()).unwrap_or(u8::MAX)];
    named.extend_from_slice(name);
    named.extend_from_slice(content);
    named
}

/// Seals and opens the cookies, and keeps the sessions it opened under Transit, so that OpenBao
/// is asked once per new cookie per server.
pub(super) struct Sessions {
    sealer: Sealer,
    opened: Mutex<HashMap<[u8; 32], Session>>,
}

impl Sessions {
    pub(super) fn new(sealer: Sealer) -> Self {
        Self {
            sealer,
            opened: Mutex::new(HashMap::new()),
        }
    }

    /// `value` sealed as the cookie `name`'s value.
    pub(super) async fn seal<T: Serialize>(&self, name: &str, value: &T) -> Result<String, String> {
        let plaintext = serde_json::to_vec(value).map_err(|error| error.to_string())?;
        self.sealer.seal(name, &plaintext).await
    }

    /// The sign-in in progress the sign-in cookie's `value` holds.
    pub(super) async fn open_login(&self, value: &str) -> Result<Login, Unsealed> {
        self.open(LOGIN_COOKIE, value).await
    }

    /// The session the session cookie's `value` holds, whether or not it has ended; `now` decides
    /// whether a session kept open under Transit is still kept.
    pub(super) async fn open_session(&self, value: &str, now: i64) -> Result<Session, Unsealed> {
        if !self.sealer.is_transit() {
            return self.open(SESSION_COOKIE, value).await;
        }
        let digest: [u8; 32] = Sha256::digest(value.as_bytes()).into();
        let kept = self
            .opened
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&digest)
            .filter(|session| session.expires_at > now)
            .cloned();
        if let Some(session) = kept {
            return Ok(session);
        }
        let session: Session = self.open(SESSION_COOKIE, value).await?;
        let mut opened = self.opened.lock().unwrap_or_else(PoisonError::into_inner);
        if opened.len() >= CACHE_LIMIT {
            opened.retain(|_, session| session.expires_at > now);
            if opened.len() >= CACHE_LIMIT {
                opened.clear();
            }
        }
        opened.insert(digest, session.clone());
        Ok(session)
    }

    async fn open<T: DeserializeOwned>(&self, name: &str, value: &str) -> Result<T, Unsealed> {
        let plaintext = self.sealer.open(name, value).await?;
        serde_json::from_slice(&plaintext).map_err(|_| Unsealed::Unopened)
    }
}

/// The value of the cookie `name` among the request's `Cookie` headers.
pub(super) fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| {
            let (key, value) = pair.trim().split_once('=')?;
            (key == name).then_some(value)
        })
}

/// The `Set-Cookie` value that sets the cookie `name` to `value` for `max_age` seconds.
pub(super) fn set_cookie(name: &str, value: &str, max_age: i64) -> HeaderValue {
    let text = format!(
        "{name}={value}; Path=/; Max-Age={}; HttpOnly; Secure; SameSite=Lax",
        max_age.max(0)
    );
    // A sealed value is base64url, which a header value always takes.
    HeaderValue::from_str(&text).unwrap_or_else(|_| clear_cookie(name))
}

/// The `Set-Cookie` value that clears the cookie `name`.
pub(super) fn clear_cookie(name: &str) -> HeaderValue {
    let text = format!("{name}=; Path=/; Max-Age=0; HttpOnly; Secure; SameSite=Lax");
    HeaderValue::from_str(&text).unwrap_or(HeaderValue::from_static("__Host-codehub=; Max-Age=0"))
}
