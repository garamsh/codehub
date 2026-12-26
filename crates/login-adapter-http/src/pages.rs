//! What every page shares: the plain HTML around it, the headers that keep it from being framed,
//! running scripts of another origin or leaking the token in its address to another origin
//! (issue #470, lead decisions of 2026-12-26 and 2026-12-27), and the refusal of a
//! state-changing request from another origin.

use std::sync::{Arc, LazyLock};

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::LoginRoutes;

/// Where the passkey script is served; the pages load no other.
pub(crate) const PASSKEY_SCRIPT_PATH: &str = "/assets/passkey.js";

/// The script that runs the passkey ceremonies in the browser.
const PASSKEY_SCRIPT: &str = include_str!("passkey.js");

/// Scripts only from the module's own origin, so no inline script runs; no frame; forms posted, and
/// their answers redirected, only to `form_action`.
pub(crate) fn content_security_policy(form_action: &str) -> String {
    format!(
        "default-src 'none'; script-src 'self'; connect-src 'self'; form-action {form_action}; frame-ancestors 'none'; base-uri 'none'"
    )
}

/// The policy of a page whose forms stay with the module.
static OWN_POLICY: LazyLock<Option<HeaderValue>> =
    LazyLock::new(|| HeaderValue::from_str(&content_security_policy("'self'")).ok());

/// The headers every page and every answer of its routes carries, but the policy where a page set
/// one of its own. The referrer is sent to the
/// module's own origin alone: under `no-referrer` a browser posts a page's form with `Origin`
/// `null`, which [`same_origin`] refuses.
fn guard(headers: &mut HeaderMap) {
    if let (false, Some(policy)) = (
        headers.contains_key(header::CONTENT_SECURITY_POLICY),
        &*OWN_POLICY,
    ) {
        headers.insert(header::CONTENT_SECURITY_POLICY, policy.clone());
    }
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
}

/// Refuses a request other than a GET or a HEAD unless its browser says it comes from the module's
/// own origin, and puts [`guard`]'s headers on every answer.
///
/// A browser sends `Origin` with every POST, a form's and a script's alike, so its absence is
/// refused too; `Sec-Fetch-Site`, where sent, must say `same-origin`.
pub(crate) async fn same_origin(
    State(routes): State<Arc<LoginRoutes>>,
    request: Request,
    next: Next,
) -> Response {
    let changes = !matches!(*request.method(), Method::GET | Method::HEAD);
    let mut answer = if changes && !from_origin(request.headers(), routes.relying_party.origin()) {
        page(
            StatusCode::FORBIDDEN,
            "Refused",
            "<p>This request did not come from a page of this sign-in service, so it was refused.</p>",
        )
    } else {
        next.run(request).await
    };
    guard(answer.headers_mut());
    answer
}

/// Whether `headers` say the request comes from `origin` exactly.
fn from_origin(headers: &HeaderMap, origin: &str) -> bool {
    let site_is_same = headers
        .get("sec-fetch-site")
        .is_none_or(|site| site.as_bytes() == b"same-origin");
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let named = matches!(
        (origins.next(), origins.next()),
        (Some(named), None) if named.as_bytes() == origin.as_bytes()
    );
    site_is_same && named
}

/// The passkey script.
pub(crate) async fn passkey_script() -> Response {
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/javascript; charset=utf-8"),
        )],
        PASSKEY_SCRIPT,
    )
        .into_response()
}

/// `text` with the characters that mean something in HTML written as references, so it reads as
/// text in an element's content and in a quoted attribute.
pub(crate) fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// A page titled `title` whose body is `body`, HTML its caller escaped, answered with `status`.
pub(crate) fn page(status: StatusCode, title: &str, body: &str) -> Response {
    let title = escape(title);
    (
        status,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        )],
        format!(
            "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{title}</title>\n<script src=\"{PASSKEY_SCRIPT_PATH}\" defer></script>\n</head>\n<body>\n<h1>{title}</h1>\n{body}\n</body>\n</html>\n"
        ),
    )
        .into_response()
}

/// A redirect to `location`, a path of this module or a client's registered redirect URI, after a
/// POST or for a GET.
pub(crate) fn see_other(location: &str) -> Response {
    match HeaderValue::from_str(location) {
        Ok(location) => (StatusCode::SEE_OTHER, [(header::LOCATION, location)]).into_response(),
        Err(_) => failed(&"a redirect to a location that is no header value"),
    }
}

/// The page of a request the module failed rather than refused: 500, with `failure` logged and not
/// shown, since it may name the store.
pub(crate) fn failed(failure: &dyn std::fmt::Display) -> Response {
    tracing::warn!(%failure, "the login module failed a page");
    page(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Something went wrong",
        "<p>The sign-in service could not answer. Try again later.</p>",
    )
}

/// A form posting to `action` with the hidden `fields`, then `inputs`, HTML its caller escaped,
/// and a button labelled `submit`.
pub(crate) fn form(action: &str, fields: &[(&str, &str)], inputs: &str, submit: &str) -> String {
    let hidden: String = fields
        .iter()
        .map(|(name, value)| {
            format!(
                "<input type=\"hidden\" name=\"{}\" value=\"{}\">",
                escape(name),
                escape(value)
            )
        })
        .collect();
    format!(
        "<form method=\"post\" action=\"{}\">{hidden}{inputs}<button type=\"submit\">{}</button></form>",
        escape(action),
        escape(submit)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_what_would_end_text_or_an_attribute() {
        assert_eq!(
            escape(r#"<a href="x" title='y'>&</a>"#),
            "&lt;a href=&quot;x&quot; title=&#39;y&#39;&gt;&amp;&lt;/a&gt;"
        );
        assert_eq!(escape("Ada 김가람"), "Ada 김가람");
    }

    #[test]
    fn a_request_is_from_the_origin_only_with_one_exact_origin_and_a_same_origin_fetch() {
        let origin = "https://login.example.com";
        let headers = |pairs: &[(&'static str, &'static str)]| {
            let mut headers = HeaderMap::new();
            for (name, value) in pairs {
                headers.append(*name, HeaderValue::from_static(value));
            }
            headers
        };
        assert!(from_origin(&headers(&[("origin", origin)]), origin));
        assert!(from_origin(
            &headers(&[("origin", origin), ("sec-fetch-site", "same-origin")]),
            origin
        ));
        for refused in [
            headers(&[]),
            headers(&[("origin", "https://evil.example")]),
            headers(&[("origin", "https://login.example.com:443")]),
            headers(&[("origin", "null")]),
            headers(&[("origin", origin), ("origin", origin)]),
            headers(&[("origin", origin), ("sec-fetch-site", "same-site")]),
            headers(&[("origin", origin), ("sec-fetch-site", "cross-site")]),
        ] {
            assert!(!from_origin(&refused, origin), "{refused:?}");
        }
    }
}
