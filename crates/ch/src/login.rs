//! The RFC 8628 device authorization grant against the issuer's discovery document. The access
//! token it returns is not read: the server says whom it identifies (ADR 0085). Where the issuer
//! gives a refresh token with it, that renews it (RFC 6749, section 6).

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::{Client, Response};
use serde::Deserialize;

use crate::api::encode;
use crate::failure::Failure;
use crate::state::Refresh;

/// The grant type of the token request (RFC 8628, section 3.4).
const GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// How long to wait between polls where the issuer names no interval (RFC 8628, section 3.2).
const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);

/// How much longer to wait after `slow_down` (RFC 8628, section 3.5).
const SLOW_DOWN: Duration = Duration::from_secs(5);

/// The scope that asks for a refresh token (OpenID Connect Core 1.0, section 11).
const OFFLINE_ACCESS: &str = "offline_access";

/// How long a renewal may take, since other runs of `ch` wait for it.
const RENEWAL_LIMIT: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
struct Discovery {
    #[serde(default)]
    scopes_supported: Vec<String>,
    device_authorization_endpoint: Option<String>,
    token_endpoint: String,
}

#[derive(Deserialize)]
struct DeviceAuthorization {
    device_code: String,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    expires_in: u64,
    interval: Option<u64>,
}

/// An error answer (RFC 6749, section 5.2).
#[derive(Deserialize)]
struct ErrorAnswer {
    error: String,
}

#[derive(Default, Deserialize)]
struct TokenAnswer {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    error: Option<String>,
    error_description: Option<String>,
}

/// The tokens the issuer answered.
#[derive(Debug, PartialEq, Eq)]
pub struct Tokens {
    /// The access token.
    pub access_token: String,
    /// What renews it, where the issuer gave a refresh token and said when the access token
    /// expires.
    pub refresh: Option<Refresh>,
}

/// Why the issuer renewed no token.
#[derive(Debug)]
pub enum RenewalError {
    /// It takes the refresh token no more (`invalid_grant`), so the login is over.
    Refused,
    /// It could not be asked, or answered neither tokens nor `invalid_grant`.
    Failed(String),
}

/// The time, in seconds since 1970.
#[must_use]
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// What renews an access token asked for at `asked_at` from `token_endpoint` as `client_id`.
fn refresh(
    token_endpoint: &str,
    client_id: &str,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    asked_at: u64,
) -> Option<Refresh> {
    Some(Refresh {
        token_endpoint: token_endpoint.to_owned(),
        client_id: client_id.to_owned(),
        refresh_token: refresh_token?,
        expires_at: asked_at.saturating_add(expires_in?),
    })
}

/// Trades the refresh token of `kept` for new tokens. An issuer that answers no new refresh token
/// leaves the one it took valid (RFC 6749, section 6), so that is kept.
///
/// # Errors
///
/// [`RenewalError::Refused`] where the issuer answers 400 or 401 with `invalid_grant` (RFC 6749,
/// section 5.2), and [`RenewalError::Failed`] otherwise: any other error, `invalid_client` say, is
/// about the request and leaves the refresh token as good as it was.
pub async fn renew(http: &Client, kept: &Refresh) -> Result<Tokens, RenewalError> {
    let failed = |error: reqwest::Error| RenewalError::Failed(error.without_url().to_string());
    let asked_at = now();
    let answer = http
        .post(&kept.token_endpoint)
        .timeout(RENEWAL_LIMIT)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!(
            "grant_type=refresh_token&refresh_token={}&client_id={}",
            encode(&kept.refresh_token),
            encode(&kept.client_id)
        ))
        .send()
        .await
        .map_err(failed)?;
    let status = answer.status();
    if !status.is_success() {
        let refused = matches!(status.as_u16(), 400 | 401);
        return Err(match answer.json::<ErrorAnswer>().await {
            Ok(answer) if refused && answer.error == "invalid_grant" => RenewalError::Refused,
            Ok(answer) => RenewalError::Failed(format!(
                "the token endpoint answered {status}: {}",
                answer.error
            )),
            Err(_) => RenewalError::Failed(format!("the token endpoint answered {status}")),
        });
    }
    let answer: TokenAnswer = answer.json().await.map_err(failed)?;
    let access_token = answer.access_token.ok_or_else(|| {
        RenewalError::Failed("the token endpoint answered no access_token".to_owned())
    })?;
    Ok(Tokens {
        access_token,
        refresh: refresh(
            &kept.token_endpoint,
            &kept.client_id,
            Some(
                answer
                    .refresh_token
                    .unwrap_or_else(|| kept.refresh_token.clone()),
            ),
            answer.expires_in,
            asked_at,
        ),
    })
}

/// What a token answer means for the poll.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// The user approved: the access token, and the refresh token and lifetime answered with it.
    Done(String, Option<String>, Option<u64>),
    /// Ask again after this long.
    Retry(Duration),
    /// The grant failed.
    Fail(String),
}

/// What to do after `answer`, polling every `interval`.
fn step(interval: Duration, answer: TokenAnswer) -> Step {
    match (answer.access_token, answer.error) {
        (Some(token), _) => Step::Done(token, answer.refresh_token, answer.expires_in),
        (None, Some(error)) => match error.as_str() {
            "authorization_pending" => Step::Retry(interval),
            "slow_down" => Step::Retry(interval + SLOW_DOWN),
            _ => Step::Fail(match answer.error_description {
                Some(description) => format!("login failed: {error}: {description}"),
                None => format!("login failed: {error}"),
            }),
        },
        (None, None) => {
            Step::Fail("the token endpoint answered neither a token nor an error".to_owned())
        }
    }
}

/// A device authorization the user has yet to approve.
pub struct DeviceFlow {
    token_endpoint: String,
    client_id: String,
    device_code: String,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    interval: Duration,
    deadline: Instant,
}

/// Asks `endpoint`, a device authorization endpoint, for a code to log in with for `scope`.
async fn authorize(
    http: &Client,
    endpoint: &str,
    client_id: &str,
    scope: &str,
) -> Result<Response, Failure> {
    Ok(http
        .post(endpoint)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!(
            "client_id={}&scope={}",
            encode(client_id),
            encode(scope)
        ))
        .send()
        .await?)
}

/// Asks the issuer's device authorization endpoint for a code, and for a refresh token where the
/// issuer advertises the scope that asks for one and grants it to the client.
///
/// # Errors
///
/// Fails where the issuer cannot be reached, advertises no device authorization endpoint, or
/// answers in a form that is not RFC 8628's.
pub async fn start(http: &Client, issuer: &str, client_id: &str) -> Result<DeviceFlow, Failure> {
    let discovery_url = format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    );
    let discovery: Discovery = http
        .get(discovery_url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let endpoint = discovery.device_authorization_endpoint.ok_or_else(|| {
        Failure::Other("the issuer advertises no device authorization endpoint".to_owned())
    })?;
    let offline = discovery
        .scopes_supported
        .iter()
        .any(|scope| scope == OFFLINE_ACCESS);
    let mut answer = if offline {
        let scope = format!("openid {OFFLINE_ACCESS}");
        authorize(http, &endpoint, client_id, &scope).await?
    } else {
        authorize(http, &endpoint, client_id, "openid").await?
    };
    if offline && let Err(status) = answer.error_for_status_ref() {
        // An issuer may advertise the scope and refuse it to this client.
        match answer.json::<ErrorAnswer>().await {
            Ok(refusal) if refusal.error == "invalid_scope" => {
                answer = authorize(http, &endpoint, client_id, "openid").await?;
            }
            Ok(_) | Err(_) => return Err(status.into()),
        }
    }
    let authorization: DeviceAuthorization = answer.error_for_status()?.json().await?;
    Ok(DeviceFlow {
        token_endpoint: discovery.token_endpoint,
        client_id: client_id.to_owned(),
        device_code: authorization.device_code,
        user_code: authorization.user_code,
        verification_uri: authorization.verification_uri,
        verification_uri_complete: authorization.verification_uri_complete,
        interval: authorization
            .interval
            .map_or(DEFAULT_INTERVAL, Duration::from_secs),
        deadline: Instant::now() + Duration::from_secs(authorization.expires_in),
    })
}

impl DeviceFlow {
    /// What to tell the user: where to go and the code to enter.
    #[must_use]
    pub fn prompt(&self) -> String {
        let mut prompt = format!(
            "To log in, open {} and enter the code {}",
            self.verification_uri, self.user_code
        );
        if let Some(complete) = &self.verification_uri_complete {
            prompt.push_str(&format!("\nOr open {complete}"));
        }
        prompt
    }

    /// Polls the token endpoint until the user approves, and returns the tokens.
    ///
    /// # Errors
    ///
    /// Fails where the user denies, the code expires or the endpoint cannot be reached.
    pub async fn poll(self, http: &Client) -> Result<Tokens, Failure> {
        let body = format!(
            "grant_type={}&device_code={}&client_id={}",
            encode(GRANT_TYPE),
            encode(&self.device_code),
            encode(&self.client_id)
        );
        let mut interval = self.interval;
        loop {
            if Instant::now() + interval > self.deadline {
                return Err(Failure::Other("login failed: the code expired".to_owned()));
            }
            tokio::time::sleep(interval).await;
            let asked_at = now();
            let answer: TokenAnswer = http
                .post(&self.token_endpoint)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(body.clone())
                .send()
                .await?
                .json()
                .await?;
            match step(interval, answer) {
                Step::Done(access_token, refresh_token, expires_in) => {
                    return Ok(Tokens {
                        access_token,
                        refresh: refresh(
                            &self.token_endpoint,
                            &self.client_id,
                            refresh_token,
                            expires_in,
                            asked_at,
                        ),
                    });
                }
                Step::Retry(next) => interval = next,
                Step::Fail(message) => return Err(Failure::Other(message)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(token: Option<&str>, error: Option<&str>) -> TokenAnswer {
        TokenAnswer {
            access_token: token.map(str::to_owned),
            error: error.map(str::to_owned),
            ..TokenAnswer::default()
        }
    }

    const INTERVAL: Duration = Duration::from_secs(5);

    #[test]
    fn finishes_with_the_token() {
        assert_eq!(
            step(INTERVAL, answer(Some("t"), None)),
            Step::Done("t".to_owned(), None, None)
        );
    }

    #[test]
    fn keeps_the_interval_while_authorization_is_pending() {
        assert_eq!(
            step(INTERVAL, answer(None, Some("authorization_pending"))),
            Step::Retry(INTERVAL)
        );
    }

    #[test]
    fn waits_five_seconds_longer_after_slow_down() {
        assert_eq!(
            step(INTERVAL, answer(None, Some("slow_down"))),
            Step::Retry(Duration::from_secs(10))
        );
    }

    #[test]
    fn fails_on_any_other_error() {
        for error in ["access_denied", "expired_token"] {
            assert_eq!(
                step(INTERVAL, answer(None, Some(error))),
                Step::Fail(format!("login failed: {error}"))
            );
        }
    }
}
