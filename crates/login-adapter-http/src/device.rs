//! The device authorization endpoint (RFC 8628, section 3.1).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use login::port::driving::provider::device_flow::DeviceStartError;
use serde_json::json;

use crate::LoginRoutes;
use crate::form::{Form, json, oauth_error, repeated, server_error};

/// Starts a device authorization for the client the form names.
pub(crate) async fn start(State(routes): State<Arc<LoginRoutes>>, body: Bytes) -> Response {
    let Some(form) = Form::parse(&body) else {
        return repeated();
    };
    let Some(client_id) = form.get("client_id") else {
        return oauth_error("invalid_request", Some("client_id is required"));
    };
    match routes
        .device
        .start(client_id, form.get("scope"), (routes.clock)())
        .await
    {
        Ok(started) => json(
            StatusCode::OK,
            &json!({
                "device_code": started.device_code.as_str(),
                "user_code": started.user_code.to_string(),
                "verification_uri": started.verification_uri,
                "verification_uri_complete": started.verification_uri_complete,
                "expires_in": started.expires_in,
                "interval": started.interval,
            }),
        ),
        Err(DeviceStartError::InvalidClient) => oauth_error("invalid_client", None),
        Err(DeviceStartError::UnauthorizedClient) => oauth_error("unauthorized_client", None),
        Err(DeviceStartError::InvalidScope(_)) => oauth_error("invalid_scope", None),
        Err(error @ (DeviceStartError::Entropy | DeviceStartError::Store(_))) => {
            server_error(&error)
        }
    }
}
