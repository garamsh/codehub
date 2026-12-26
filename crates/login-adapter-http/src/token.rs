//! The token endpoint: a form naming its grant type, answered with tokens or an OAuth error.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use login::port::driving::provider::tokens::{TokenError, TokenRequest};
use serde_json::json;

use crate::LoginRoutes;
use crate::form::{Form, json, oauth_error, repeated, server_error};

/// The grant type of a device code (RFC 8628, section 3.4).
const DEVICE_CODE: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// Exchanges the grant the form names for tokens.
pub(crate) async fn exchange(State(routes): State<Arc<LoginRoutes>>, body: Bytes) -> Response {
    let Some(form) = Form::parse(&body) else {
        return repeated();
    };
    let request = match form.get("grant_type") {
        Some("authorization_code") => TokenRequest::AuthorizationCode {
            client_id: form.get("client_id"),
            code: form.get("code"),
            redirect_uri: form.get("redirect_uri"),
            code_verifier: form.get("code_verifier"),
        },
        Some(DEVICE_CODE) => TokenRequest::DeviceCode {
            client_id: form.get("client_id"),
            device_code: form.get("device_code"),
        },
        Some("refresh_token") => TokenRequest::RefreshToken {
            client_id: form.get("client_id"),
            refresh_token: form.get("refresh_token"),
            scope: form.get("scope"),
        },
        Some(_) => return oauth_error("unsupported_grant_type", None),
        None => return oauth_error("invalid_request", Some("grant_type is required")),
    };
    match routes.tokens.exchange(request, (routes.clock)()).await {
        Ok(answer) => {
            let mut body = json!({
                "access_token": answer.access_token,
                "token_type": "Bearer",
                "expires_in": answer.expires_in,
                "scope": answer.scope.to_string(),
            });
            if let Some(fields) = body.as_object_mut() {
                if let Some(refresh) = &answer.refresh_token {
                    fields.insert("refresh_token".to_owned(), json!(refresh.as_str()));
                }
                if let Some(id_token) = &answer.id_token {
                    fields.insert("id_token".to_owned(), json!(id_token));
                }
            }
            json(StatusCode::OK, &body)
        }
        Err(error) => refused(&error),
    }
}

/// The answer to a token request that got no tokens.
fn refused(error: &TokenError) -> Response {
    match (error.code(), error) {
        (Some(code), TokenError::InvalidRequest(description)) => {
            oauth_error(code, Some(description))
        }
        (Some(code), _) => oauth_error(code, None),
        (None, _) => server_error(error),
    }
}
