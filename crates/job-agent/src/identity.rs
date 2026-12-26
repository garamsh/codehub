//! A check's job's identity token (ADR 0094, ADR 0122), handed to its command as a file the agent
//! writes again before the token expires, named by `CODEHUB_ID_TOKEN_FILE` (issue #381, lead
//! decision of 2026-12-26 on item 8).

use std::convert::Infallible;
use std::fmt;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;

use crate::api::{ApiError, IdentityAnswer, JobApi};

/// The variable that names the file holding the command's identity token.
pub const IDENTITY_TOKEN_FILE: &str = "CODEHUB_ID_TOKEN_FILE";

/// The longest identity token the agent hands over. The tail of a command's output keeps this many
/// bytes more than it reports, so that a token the cut falls inside is still found and masked.
pub const IDENTITY_TOKEN_LIMIT: usize = 8 * 1024;

/// An identity token as the job API issued it, with how long it lives.
pub(crate) struct IdentityToken {
    value: String,
    lifetime: Duration,
}

impl fmt::Debug for IdentityToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IdentityToken")
            .field("lifetime", &self.lifetime)
            .finish_non_exhaustive()
    }
}

/// The claims the agent reads of a token it hands over; it verifies no signature.
#[derive(Deserialize)]
struct Lifetime {
    iat: u64,
    exp: u64,
}

impl TryFrom<String> for IdentityToken {
    type Error = ApiError;

    /// The token `value`, a JWT whose claims hold `iat` and an `exp` after it. No error names the
    /// value.
    fn try_from(value: String) -> Result<Self, ApiError> {
        let malformed = |reason: &str| ApiError::Malformed(format!("the identity token {reason}"));
        if value.len() > IDENTITY_TOKEN_LIMIT {
            return Err(malformed("is longer than the agent hands over"));
        }
        if !value.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(malformed("is not printable ASCII"));
        }
        let mut parts = value.split('.');
        let claims = match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(_), Some(claims), Some(_), None) => claims,
            _ => return Err(malformed("is not a JWT")),
        };
        let claims = URL_SAFE_NO_PAD
            .decode(claims)
            .map_err(|_| malformed("has claims that are not base64url"))?;
        let claims: Lifetime =
            serde_json::from_slice(&claims).map_err(|_| malformed("has no numeric iat and exp"))?;
        let lifetime = claims
            .exp
            .checked_sub(claims.iat)
            .filter(|seconds| *seconds > 0)
            .ok_or_else(|| malformed("expires no later than it was issued"))?;
        Ok(Self {
            value,
            lifetime: Duration::from_secs(lifetime),
        })
    }
}

impl IdentityToken {
    /// How long after it was issued the token expires, by the server's own `iat` and `exp`.
    pub(crate) const fn lifetime(&self) -> Duration {
        self.lifetime
    }
}

/// Where a check's command reads its identity token, and every token written there, which the
/// tail of its output masks as it masks a secret's value.
#[derive(Clone)]
pub struct IdentityFile {
    path: PathBuf,
    written: Arc<Mutex<Vec<String>>>,
}

impl fmt::Debug for IdentityFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IdentityFile")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl IdentityFile {
    /// The file `path`, with nothing written to it yet.
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            written: Arc::default(),
        }
    }

    /// The file's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every token written to the file so far.
    #[must_use]
    pub fn tokens(&self) -> Vec<String> {
        self.written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The file a new token is written to before it takes the file's place.
    fn next(&self) -> PathBuf {
        let mut name = self.path.clone().into_os_string();
        name.push(".next");
        PathBuf::from(name)
    }

    /// Makes `token` the file's content: written, readable by its owner alone, under another name
    /// that then replaces the file, so that the command never reads a part of it. The token is
    /// masked from the moment it is written.
    pub(crate) async fn write(&self, token: &IdentityToken) -> std::io::Result<()> {
        self.written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(token.value.clone());
        let next = self.next();
        let path = self.path.clone();
        let value = token.value.clone();
        tokio::task::spawn_blocking(move || {
            remove(&next)?;
            // `create_new` refuses a file or a link already at the name, so the mode is this
            // file's own.
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&next)?;
            file.write_all(value.as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&next, &path)
        })
        .await
        .map_err(std::io::Error::other)?
    }

    /// Removes the file and any token not yet in its place.
    pub(crate) async fn remove(&self) -> std::io::Result<()> {
        let next = self.next();
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            remove(&next)?;
            remove(&path)
        })
        .await
        .map_err(std::io::Error::other)?
    }
}

fn remove(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        Ok(()) | Err(_) => Ok(()),
    }
}

/// The identity token `api` issues, or none where it issues none to this job, logging the
/// server's reason in one line where it refuses this job one.
///
/// # Errors
///
/// The [`ApiError`] of a call that failed beyond its retries.
pub(crate) async fn fetch(api: &JobApi) -> Result<Option<IdentityToken>, ApiError> {
    match api.identity_token().await? {
        IdentityAnswer::Token(value) => IdentityToken::try_from(value).map(Some),
        IdentityAnswer::Absent => Ok(None),
        IdentityAnswer::Refused(reason) => {
            eprintln!("{}", refused_line(&reason));
            Ok(None)
        }
    }
}

/// The one line the agent logs where the server gives a job no identity token, naming the reason
/// it gave (lead decision of 2026-12-26 on issue #575). A refusal carries no token, so none is in
/// it.
fn refused_line(reason: &str) -> String {
    format!(
        "job-agent: the server gives this job no identity token ({reason}); running its command \
         without one"
    )
}

/// Writes a new token to `file` each time half the lifetime of the last one has passed, starting
/// from a token of `lifetime`, and never returns: the command's end ends it. A token that could not
/// be fetched or written is tried again after `pause`, while the last one stays; once the job API
/// issues none, the last one stays until the command ends.
pub(crate) async fn renew(
    api: &JobApi,
    file: &IdentityFile,
    lifetime: Duration,
    pause: Duration,
) -> Infallible {
    let mut wait = lifetime / 2;
    loop {
        tokio::time::sleep(wait).await;
        wait = match fetch(api).await {
            Ok(Some(token)) => match file.write(&token).await {
                Ok(()) => token.lifetime() / 2,
                Err(error) => {
                    eprintln!("job-agent: writing the renewed identity token failed: {error}");
                    pause
                }
            },
            Ok(None) => match std::future::pending::<Infallible>().await {},
            Err(error) => {
                eprintln!("job-agent: renewing the identity token failed: {error}");
                pause
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_is_logged_on_one_line_naming_the_servers_reason() {
        let line = refused_line("job 7's check is in a folder whose name is not UTF-8");

        assert!(
            line.contains("job 7's check is in a folder whose name is not UTF-8"),
            "{line}"
        );
        assert!(line.contains("without one"), "{line}");
        assert!(!line.contains('\n'), "{line}");
    }

    fn jwt(claims: &str) -> String {
        format!(
            "eyJhbGciOiJSUzI1NiJ9.{}.c2ln",
            URL_SAFE_NO_PAD.encode(claims)
        )
    }

    #[test]
    fn a_token_lives_from_its_iat_to_its_exp() {
        let token = IdentityToken::try_from(jwt(r#"{"iat":1000,"exp":1300,"sub":"x"}"#)).unwrap();
        assert_eq!(token.lifetime(), Duration::from_secs(300));
    }

    #[test]
    fn a_token_that_is_no_jwt_or_has_no_lifetime_is_refused_without_naming_it() {
        let too_long = jwt(&format!(
            r#"{{"iat":1,"exp":2,"pad":"{}"}}"#,
            "a".repeat(IDENTITY_TOKEN_LIMIT)
        ));
        for refused in [
            "opaque".to_owned(),
            "a.b".to_owned(),
            "a.b.c.d".to_owned(),
            jwt(r#"{"iat":1000}"#),
            jwt(r#"{"iat":1000,"exp":1000}"#),
            jwt(r#"{"iat":1000,"exp":999}"#),
            format!("{} ", jwt(r#"{"iat":1,"exp":2}"#)),
            too_long,
        ] {
            let error = IdentityToken::try_from(refused.clone()).unwrap_err();
            assert!(!error.to_string().contains(&refused), "{error}");
        }
        // The control: the same shape with a lifetime is taken.
        assert!(IdentityToken::try_from(jwt(r#"{"iat":1,"exp":2}"#)).is_ok());
    }

    #[test]
    fn neither_debug_form_shows_the_token() {
        let value = jwt(r#"{"iat":1,"exp":2}"#);
        let token = IdentityToken::try_from(value.clone()).unwrap();
        assert!(!format!("{token:?}").contains(&value));
        let file = IdentityFile::new(PathBuf::from("/token"));
        file.written.lock().unwrap().push(value.clone());
        assert!(!format!("{file:?}").contains(&value));
        // The control: the file holds the value it does not show.
        assert_eq!(file.tokens(), [value]);
    }
}
