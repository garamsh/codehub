//! Reading a form body (`application/x-www-form-urlencoded`) and writing the JSON answers of the
//! OAuth endpoints.

use std::collections::HashMap;

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

/// A form's parameters. A parameter sent with an empty value is as if it were not sent (RFC 6749,
/// section 3.1).
pub(crate) struct Form(HashMap<String, String>);

impl Form {
    /// The parameters of `body`, or `None` where a parameter is sent more than once, which
    /// [`repeated`] answers (RFC 6749, section 3.2).
    pub(crate) fn parse(body: &[u8]) -> Option<Self> {
        let mut parameters = HashMap::new();
        for (name, value) in form_urlencoded::parse(body) {
            if parameters
                .insert(name.into_owned(), value.into_owned())
                .is_some()
            {
                return None;
            }
        }
        Some(Self(parameters))
    }

    /// The value of `name`, where it was sent with one.
    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        self.0
            .get(name)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    }
}

/// The answer to a form that sends a parameter more than once.
pub(crate) fn repeated() -> Response {
    oauth_error("invalid_request", Some("a parameter is repeated"))
}

/// `body` as JSON with `status`, never to be cached, since it may carry a credential (RFC 6749,
/// section 5.1).
pub(crate) fn json(status: StatusCode, body: &Value) -> Response {
    (
        status,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (header::PRAGMA, HeaderValue::from_static("no-cache")),
        ],
        body.to_string(),
    )
        .into_response()
}

/// An OAuth error answer, 400 with `error` and its description where there is one (RFC 6749,
/// section 5.2).
pub(crate) fn oauth_error(error: &str, description: Option<&str>) -> Response {
    let body = match description {
        Some(description) => json!({ "error": error, "error_description": description }),
        None => json!({ "error": error }),
    };
    json(StatusCode::BAD_REQUEST, &body)
}

/// The answer to a request the provider failed rather than refused: 500, with `failure` logged and
/// not sent, since it may name the store or the key.
pub(crate) fn server_error(failure: &dyn std::fmt::Display) -> Response {
    tracing::warn!(%failure, "the login module failed a request");
    json(
        StatusCode::INTERNAL_SERVER_ERROR,
        &json!({ "error": "server_error" }),
    )
}

/// `answer` telling the caller to come back once `seconds` passed.
pub(crate) fn retry_after(mut answer: Response, seconds: u32) -> Response {
    answer
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
    answer
}

/// The parameters of `uri`'s query, read as a form's, or `None` where one is repeated.
pub(crate) fn query(uri: &axum::http::Uri) -> Option<Form> {
    Form::parse(uri.query().unwrap_or_default().as_bytes())
}
