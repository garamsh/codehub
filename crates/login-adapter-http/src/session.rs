//! The cookies a browser holds for the module: the session it is signed in by, and the token of a
//! passkey sign-in it started. Both carry the `__Host-` prefix, so a browser keeps them only from
//! this origin over https, for every path and no other host.

use axum::http::{HeaderMap, HeaderValue, header};

/// The cookie holding the session's token.
pub(crate) const SESSION_COOKIE: &str = "__Host-login-session";

/// The cookie holding the token of a passkey sign-in started and not finished.
pub(crate) const CEREMONY_COOKIE: &str = "__Host-login-ceremony";

/// The value of the cookie `name` that `headers` carry, where exactly one has it.
pub(crate) fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut found = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|line| line.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .filter(|(named, _)| *named == name)
        .map(|(_, value)| value);
    match (found.next(), found.next()) {
        (Some(value), None) if !value.is_empty() => Some(value),
        _ => None,
    }
}

/// How a cookie may be sent back.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SameSite {
    /// With a request from this site alone.
    Strict,
    /// Also with a top-level GET from another site, such as the link `ch login` prints.
    Lax,
}

/// The `Set-Cookie` value keeping `token` under `name` for `max_age` seconds, or for the browser's
/// session where it is `None`. The token is a [`login::domain::provider::secret::Secret`], whose
/// characters a cookie takes as they are.
pub(crate) fn set_cookie(
    name: &str,
    token: &str,
    same_site: SameSite,
    max_age: Option<u32>,
) -> Option<HeaderValue> {
    let same_site = match same_site {
        SameSite::Strict => "Strict",
        SameSite::Lax => "Lax",
    };
    let max_age = max_age
        .map(|seconds| format!("; Max-Age={seconds}"))
        .unwrap_or_default();
    HeaderValue::from_str(&format!(
        "{name}={token}; Path=/; Secure; HttpOnly; SameSite={same_site}{max_age}"
    ))
    .ok()
}

/// The `Set-Cookie` value that has the browser forget the cookie `name`.
pub(crate) fn clear_cookie(name: &str) -> Option<HeaderValue> {
    HeaderValue::from_str(&format!(
        "{name}=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0"
    ))
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(lines: &[&'static str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for line in lines {
            headers.append(header::COOKIE, HeaderValue::from_static(line));
        }
        headers
    }

    #[test]
    fn reads_the_one_cookie_of_a_name_across_lines() {
        assert_eq!(
            cookie(&headers(&["a=1; __Host-login-session=tok"]), SESSION_COOKIE),
            Some("tok")
        );
        assert_eq!(
            cookie(
                &headers(&["a=1", "__Host-login-session=tok"]),
                SESSION_COOKIE
            ),
            Some("tok")
        );
        assert_eq!(
            cookie(&headers(&["login-session=tok"]), SESSION_COOKIE),
            None
        );
        assert_eq!(
            cookie(&headers(&["__Host-login-session="]), SESSION_COOKIE),
            None
        );
    }

    #[test]
    fn two_cookies_of_one_name_name_no_session() {
        assert_eq!(
            cookie(
                &headers(&["__Host-login-session=a; __Host-login-session=b"]),
                SESSION_COOKIE
            ),
            None
        );
    }
}
