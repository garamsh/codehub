//! A client of the Kubernetes API server for the few calls the driver makes: create, delete and
//! list objects of a namespace, and watch one Pod. It authenticates with a bearer token read again
//! from its file before each call, as a projected service-account token is renewed in place.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use reqwest::{Method, StatusCode};
use serde_json::Value;

/// How long a call other than a watch may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the API server holds a watch open before it ends it, in seconds; the driver then
/// lists again and watches anew.
pub const WATCH_SECONDS: u64 = 290;

/// Why a call to the API server failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    /// The token file could not be read.
    Token(String),
    /// The server could not be reached, or the answer not read.
    Transport(String),
    /// The server answered with this status and message.
    Status(u16, String),
    /// The answer was not the JSON expected.
    Malformed(String),
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Token(error) => write!(f, "reading the Kubernetes token failed: {error}"),
            Self::Transport(error) => write!(f, "calling the Kubernetes API failed: {error}"),
            Self::Status(status, message) => {
                write!(f, "the Kubernetes API answered {status}: {message}")
            }
            Self::Malformed(error) => {
                write!(f, "the Kubernetes API's answer was not understood: {error}")
            }
        }
    }
}

impl std::error::Error for ApiError {}

/// Where the API server is and how to authenticate to it.
pub struct ApiClient {
    http: reqwest::Client,
    server: String,
    token_file: PathBuf,
}

impl ApiClient {
    /// A client of the API server at `server`, its base URL, with the bearer token in
    /// `token_file`, trusting only the certificates of the PEM bundle `ca` where given and the
    /// system's roots otherwise.
    ///
    /// # Errors
    ///
    /// A description where the bundle holds no certificate or the client cannot be built.
    pub fn new(server: &str, token_file: PathBuf, ca: Option<&[u8]>) -> Result<Self, String> {
        let builder = reqwest::Client::builder();
        let builder = match ca {
            Some(pem) => {
                let certificates = reqwest::Certificate::from_pem_bundle(pem)
                    .map_err(|error| format!("the Kubernetes CA bundle is not valid: {error}"))?;
                if certificates.is_empty() {
                    return Err("the Kubernetes CA bundle holds no certificate".to_owned());
                }
                builder.tls_certs_only(certificates)
            }
            None => builder,
        };
        let http = builder.build().map_err(|error| error.to_string())?;
        Ok(Self {
            http,
            server: server.trim_end_matches('/').to_owned(),
            token_file,
        })
    }

    async fn token(&self) -> Result<String, ApiError> {
        let token = tokio::fs::read_to_string(&self.token_file)
            .await
            .map_err(|error| ApiError::Token(format!("{}: {error}", self.token_file.display())))?;
        Ok(token.trim().to_owned())
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<reqwest::Response, ApiError> {
        let token = self.token().await?;
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.server))
            .bearer_auth(token)
            .query(query)
            .timeout(timeout);
        if let Some(body) = body {
            request = request.json(body);
        }
        request
            .send()
            .await
            .map_err(|error| ApiError::Transport(error.to_string()))
    }

    /// The JSON body of `response`, or the error its status names.
    async fn answer(response: reqwest::Response) -> Result<Value, ApiError> {
        let status = response.status();
        if status.is_success() {
            response
                .json()
                .await
                .map_err(|error| ApiError::Malformed(error.to_string()))
        } else {
            Err(status_error(status, response).await)
        }
    }

    /// Creates `object` in the collection at `path`, and returns what the server made.
    ///
    /// # Errors
    ///
    /// An [`ApiError`] where the server refuses it or cannot be reached.
    pub async fn create(&self, path: &str, object: &Value) -> Result<Value, ApiError> {
        let response = self
            .send(Method::POST, path, &[], Some(object), CALL_TIMEOUT)
            .await?;
        Self::answer(response).await
    }

    /// Deletes the object at `path`, and what it owns in the background. One that is not there
    /// is already deleted.
    ///
    /// # Errors
    ///
    /// An [`ApiError`] where the server refuses it or cannot be reached.
    pub async fn delete(&self, path: &str) -> Result<(), ApiError> {
        let response = self
            .send(
                Method::DELETE,
                path,
                &[("propagationPolicy", "Background")],
                None,
                CALL_TIMEOUT,
            )
            .await?;
        match response.status() {
            StatusCode::NOT_FOUND => Ok(()),
            status if status.is_success() => Ok(()),
            status => Err(status_error(status, response).await),
        }
    }

    /// Lists the collection at `path`, narrowed by `query` (a label or field selector).
    ///
    /// # Errors
    ///
    /// An [`ApiError`] where the server refuses it or cannot be reached.
    pub async fn list(&self, path: &str, query: &[(&str, &str)]) -> Result<Value, ApiError> {
        let response = self
            .send(Method::GET, path, query, None, CALL_TIMEOUT)
            .await?;
        Self::answer(response).await
    }

    /// Watches the collection at `path` from `version`, narrowed by `query`, and returns the
    /// events of the answer as the server sends them, one JSON object a line.
    ///
    /// # Errors
    ///
    /// An [`ApiError`] where the server refuses it or cannot be reached.
    pub async fn watch(
        &self,
        path: &str,
        query: &[(&str, &str)],
        version: &str,
    ) -> Result<Events, ApiError> {
        let seconds = WATCH_SECONDS.to_string();
        let mut full = query.to_vec();
        full.extend([
            ("watch", "true"),
            ("resourceVersion", version),
            ("timeoutSeconds", seconds.as_str()),
        ]);
        let timeout = Duration::from_secs(WATCH_SECONDS) + CALL_TIMEOUT;
        let response = self.send(Method::GET, path, &full, None, timeout).await?;
        let status = response.status();
        if status.is_success() {
            Ok(Events {
                response,
                buffer: Vec::new(),
            })
        } else {
            Err(status_error(status, response).await)
        }
    }
}

/// The events of one watch.
pub struct Events {
    response: reqwest::Response,
    buffer: Vec<u8>,
}

impl Events {
    /// The next event, or none once the server has ended the watch.
    ///
    /// # Errors
    ///
    /// An [`ApiError`] where the answer breaks off or an event is not JSON.
    pub async fn next_event(&mut self) -> Result<Option<Value>, ApiError> {
        loop {
            if let Some(end) = self.buffer.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=end).collect();
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                return serde_json::from_slice(&line)
                    .map(Some)
                    .map_err(|error| ApiError::Malformed(error.to_string()));
            }
            match self.response.chunk().await {
                Ok(Some(chunk)) => self.buffer.extend_from_slice(&chunk),
                Ok(None) if self.buffer.iter().all(u8::is_ascii_whitespace) => return Ok(None),
                Ok(None) => {
                    // The last event may come without its line's end.
                    let line = std::mem::take(&mut self.buffer);
                    return serde_json::from_slice(&line)
                        .map(Some)
                        .map_err(|error| ApiError::Malformed(error.to_string()));
                }
                Err(error) => return Err(ApiError::Transport(error.to_string())),
            }
        }
    }
}

/// The error of an answer with `status`, with the message of its `Status` object where it has one.
async fn status_error(status: StatusCode, response: reqwest::Response) -> ApiError {
    let text = response.text().await.unwrap_or_default();
    let message = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|body| {
            body.get("message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or(text);
    ApiError::Status(status.as_u16(), message)
}
