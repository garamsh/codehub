//! How a setting that holds a secret is printed. Each `Debug` of settings destructures its
//! struct without `..`, so a field added later does not compile until it is listed, and listing it
//! is the moment to decide whether it is a secret. Secrets print as `<redacted>`.

/// What stands where a secret would print.
pub(crate) const REDACTED: &str = "<redacted>";

/// The URL with the password of its userinfo, and any `password` query parameter, replaced by
/// `<redacted>`. A string that is not `scheme://authority...` is returned as `<redacted>` whole,
/// since it cannot be told where a secret sits in it.
pub(crate) fn redact_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return REDACTED.to_owned();
    };
    // The userinfo is everything up to the last `@`, so a password holding an unencoded `#`, `?`
    // or `/` is still inside it; the query and fragment are looked for only after the host.
    let (userinfo, rest) = match rest.rsplit_once('@') {
        Some((userinfo, rest)) => (format!("{}@", redact_userinfo(userinfo)), rest),
        None => (String::new(), rest),
    };
    let (location, fragment) = match rest.split_once('#') {
        Some((location, fragment)) => (location, Some(fragment)),
        None => (rest, None),
    };
    let (location, query) = match location.split_once('?') {
        Some((location, query)) => (location, Some(query)),
        None => (location, None),
    };
    let mut redacted = format!("{scheme}://{userinfo}{location}");
    if let Some(query) = query {
        let parameters: Vec<String> = query
            .split('&')
            .map(|parameter| match parameter.split_once('=') {
                Some((name, _)) if name.eq_ignore_ascii_case("password") => {
                    format!("{name}={REDACTED}")
                }
                _ => parameter.to_owned(),
            })
            .collect();
        redacted.push('?');
        redacted.push_str(&parameters.join("&"));
    }
    if let Some(fragment) = fragment {
        redacted.push('#');
        redacted.push_str(fragment);
    }
    redacted
}

/// The userinfo with everything after its first `:` replaced by `<redacted>`.
fn redact_userinfo(userinfo: &str) -> String {
    match userinfo.split_once(':') {
        Some((user, _)) => format!("{user}:{REDACTED}"),
        None => userinfo.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_a_password_given_as_a_query_parameter() {
        let shown = redact_url("postgres://db.example/codehub?sslmode=require&password=qp-secret");
        assert!(!shown.contains("qp-secret"), "{shown}");
        assert_eq!(
            shown,
            "postgres://db.example/codehub?sslmode=require&password=<redacted>"
        );
    }

    #[test]
    fn redacts_a_password_holding_an_unencoded_delimiter() {
        assert_eq!(
            redact_url("postgres://u:p#w@h/db"),
            "postgres://u:<redacted>@h/db"
        );
        assert_eq!(
            redact_url("postgres://u:p/w@h/db"),
            "postgres://u:<redacted>@h/db"
        );
        assert_eq!(
            redact_url("postgres://u:p?w@h/db"),
            "postgres://u:<redacted>@h/db"
        );
    }

    #[test]
    fn keeps_a_url_without_a_password_and_redacts_one_that_does_not_parse() {
        assert_eq!(
            redact_url("postgres://dbuser@db.example/codehub"),
            "postgres://dbuser@db.example/codehub"
        );
        assert_eq!(redact_url("not a url with pw-secret"), "<redacted>");
    }
}
