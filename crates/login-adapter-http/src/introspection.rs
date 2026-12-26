//! The introspection endpoint (RFC 7662), for the one client configured to introspect, which
//! authenticates with HTTP Basic (RFC 6749, section 2.3.1).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use login::port::driving::provider::introspection::{Introspected, IntrospectionError};
use serde_json::{Map, Value, json};

use crate::LoginRoutes;
use crate::form::{Form, json, oauth_error, repeated, server_error};

/// The client id and secret of a Basic `Authorization` header, each form-decoded after the
/// base64 is (RFC 6749, section 2.3.1).
fn basic_credentials(headers: &HeaderMap) -> Option<(String, String)> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, encoded) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = String::from_utf8(STANDARD.decode(encoded.trim()).ok()?).ok()?;
    let (id, secret) = decoded.split_once(':')?;
    let form_decoded = |text: &str| -> String {
        // A raw `&` would end the one parameter early; an encoded one is `%26` already.
        form_urlencoded::parse(format!("v={}", text.replace('&', "%26")).as_bytes())
            .next()
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default()
    };
    Some((form_decoded(id), form_decoded(secret)))
}

/// 401 with the scheme to authenticate with.
fn unauthenticated() -> Response {
    let mut answer = oauth_error("invalid_client", None);
    *answer.status_mut() = StatusCode::UNAUTHORIZED;
    answer.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"login\""),
    );
    answer.into_response()
}

/// Whether the form's token is active, and its claims where it is.
pub(crate) async fn introspect(
    State(routes): State<Arc<LoginRoutes>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some((client_id, client_secret)) = basic_credentials(&headers) else {
        return unauthenticated();
    };
    let Some(form) = Form::parse(&body) else {
        return repeated();
    };
    let Some(token) = form.get("token") else {
        return oauth_error("invalid_request", Some("token is required"));
    };
    let introspected = routes
        .introspection
        .introspect(&client_id, &client_secret, token, (routes.clock)())
        .await;
    match introspected {
        Ok(Introspected::Inactive) => json(StatusCode::OK, &json!({ "active": false })),
        Ok(Introspected::Active(claims)) => {
            let mut answer = Map::new();
            answer.insert("active".to_owned(), json!(true));
            answer.insert("iss".to_owned(), json!(claims.issuer.as_str()));
            answer.insert("sub".to_owned(), json!(claims.subject.to_string()));
            answer.insert("aud".to_owned(), json!(claims.audience.as_str()));
            answer.insert("client_id".to_owned(), json!(claims.client_id.as_str()));
            if !claims.scope.is_empty() {
                answer.insert("scope".to_owned(), json!(claims.scope.to_string()));
            }
            answer.insert("token_type".to_owned(), json!("Bearer"));
            answer.insert("iat".to_owned(), json!(claims.issued_at));
            answer.insert("exp".to_owned(), json!(claims.expires_at));
            answer.insert("jti".to_owned(), json!(claims.token_id));
            json(StatusCode::OK, &Value::Object(answer))
        }
        Err(IntrospectionError::Unauthenticated) => unauthenticated(),
        Err(error @ (IntrospectionError::Store(_) | IntrospectionError::Suspensions(_))) => {
            server_error(&error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn reads_the_basic_credentials_form_decoded() {
        let encoded = STANDARD.encode("codehub%3Acore:s3cret+part%2B");

        assert_eq!(
            basic_credentials(&headers(&format!("Basic {encoded}"))),
            Some(("codehub:core".to_owned(), "s3cret part+".to_owned()))
        );
    }

    #[test]
    fn reads_no_credentials_from_another_scheme_or_without_a_colon() {
        let encoded = STANDARD.encode("codehub:s3cret");
        assert!(basic_credentials(&headers(&format!("basic {encoded}"))).is_some());

        assert_eq!(
            basic_credentials(&headers(&format!("Bearer {encoded}"))),
            None
        );
        let no_colon = STANDARD.encode("codehub");
        assert_eq!(
            basic_credentials(&headers(&format!("Basic {no_colon}"))),
            None
        );
        assert_eq!(basic_credentials(&HeaderMap::new()), None);
    }
}
