//! The pages, in process (ADR 0108, step 2; issue #470, lead decisions of 2026-12-26): signing in
//! with a recovery code or a passkey, accepting an invitation, approving a device, the admins'
//! page, and what keeps them from another origin's reach.

#[cfg(test)]
pub mod common;

use std::sync::atomic::Ordering;

use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair as _};
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::{
    ADMIN_CODE, Answer, Harness, ISSUER, LOOPBACK_URI, NOW, REDIRECT_URI, admin, harness,
    harness_trusting, post, send,
};
use login::port::driven::provider::directory::Directory as _;
use login_adapter_http::{ProxyRange, TrustedProxies};
use serde_json::{Value, json};

/// The cookie a session is kept in.
const SESSION: &str = "__Host-login-session";

/// The cookie a passkey sign-in's token is kept in.
const CEREMONY: &str = "__Host-login-ceremony";

/// A request from a page of the issuer's origin: `method` of `path` with `cookies` and, where
/// given, `body` of `content_type`, from `X-Forwarded-For` `forwarded` where given.
#[cfg(test)]
fn from_page(
    method: &str,
    path: &str,
    cookies: &[(&str, &str)],
    body: Option<(&str, String)>,
    forwarded: Option<&str>,
) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::ORIGIN, ISSUER)
        .header("sec-fetch-site", "same-origin");
    let cookies: Vec<String> = cookies
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    if !cookies.is_empty() {
        request = request.header(header::COOKIE, cookies.join("; "));
    }
    if let Some(forwarded) = forwarded {
        request = request.header("x-forwarded-for", forwarded);
    }
    match body {
        Some((content_type, body)) => request
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(body))
            .unwrap(),
        None => request.body(Body::empty()).unwrap(),
    }
}

/// A form POST from a page of the issuer's origin, signed in by `session` where given.
#[cfg(test)]
fn form(path: &str, form: &str, session: Option<&str>) -> Request<Body> {
    let cookies: Vec<(&str, &str)> = session.map(|token| (SESSION, token)).into_iter().collect();
    from_page(
        "POST",
        path,
        &cookies,
        Some(("application/x-www-form-urlencoded", form.to_owned())),
        None,
    )
}

/// A JSON POST from the passkey script, with `cookies`.
#[cfg(test)]
fn script(path: &str, body: &Value, cookies: &[(&str, &str)]) -> Request<Body> {
    from_page(
        "POST",
        path,
        cookies,
        Some(("application/json", body.to_string())),
        None,
    )
}

/// A GET of `path`, signed in by `session` where given.
#[cfg(test)]
fn page(path: &str, session: Option<&str>) -> Request<Body> {
    let cookies: Vec<(&str, &str)> = session.map(|token| (SESSION, token)).into_iter().collect();
    from_page("GET", path, &cookies, None, None)
}

/// The value `answer` sets the cookie `name` to, and the attributes after it.
#[cfg(test)]
fn set_cookie(answer: &Answer, name: &str) -> Option<(String, String)> {
    answer
        .headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|line| {
            let (pair, attributes) = line.split_once("; ").unwrap_or((line, ""));
            let (named, value) = pair.split_once('=')?;
            (named == name).then(|| (value.to_owned(), attributes.to_owned()))
        })
}

/// The answer's `Location`.
#[cfg(test)]
fn location(answer: &Answer) -> Option<&str> {
    answer
        .headers
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
}

/// Signs the admin in with their recovery code: the session's token.
#[cfg(test)]
async fn admin_session(harness: &Harness) -> String {
    let answer = send(
        &harness.router,
        form("/sign-in/recovery", &format!("code={ADMIN_CODE}"), None),
    )
    .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.text);
    set_cookie(&answer, SESSION).unwrap().0
}

/// The admin invites `name` and the invitation is accepted: the new person's session, the
/// admin's, signed in with their one code, and the accepting page's text.
#[cfg(test)]
async fn invited(harness: &Harness, name: &str) -> (String, String, String) {
    let admin = admin_session(harness).await;
    let made = send(
        &harness.router,
        form("/people/invitations", &format!("name={name}"), Some(&admin)),
    )
    .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text);
    let link_start = made
        .text
        .find(&format!("{ISSUER}/invitation?token="))
        .unwrap();
    let token: String = made.text[link_start..]
        .trim_start_matches(&format!("{ISSUER}/invitation?token="))
        .chars()
        .take_while(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
        .collect();
    let accepted = send(
        &harness.router,
        form("/invitation", &format!("token={token}"), None),
    )
    .await;
    assert_eq!(accepted.status, StatusCode::OK, "{}", accepted.text);
    (
        set_cookie(&accepted, SESSION).unwrap().0,
        admin,
        accepted.text,
    )
}

#[tokio::test]
async fn every_page_forbids_framing_other_scripts_and_a_referrer_to_another_origin() {
    let harness = harness();
    for answer in [
        send(&harness.router, page("/sign-in", None)).await,
        send(&harness.router, page("/invitation?token=abc", None)).await,
        send(&harness.router, page("/assets/passkey.js", None)).await,
        send(&harness.router, form("/sign-in/recovery", "code=x", None)).await,
    ] {
        let header = |name: &str| {
            answer
                .headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let policy = header("content-security-policy").unwrap();
        assert!(policy.contains("frame-ancestors 'none'"), "{policy}");
        assert!(policy.contains("script-src 'self'"), "{policy}");
        assert!(!policy.contains("unsafe-inline"), "{policy}");
        assert_eq!(header("referrer-policy").as_deref(), Some("same-origin"));
        assert_eq!(header("x-content-type-options").as_deref(), Some("nosniff"));
        assert_eq!(header("cache-control").as_deref(), Some("no-store"));
    }
}

#[tokio::test]
async fn a_page_holds_no_inline_script_and_loads_the_passkey_script_from_its_origin() {
    let harness = harness();

    let signing_in = send(&harness.router, page("/sign-in", None)).await;
    assert_eq!(signing_in.status, StatusCode::OK);
    assert!(
        signing_in
            .text
            .contains("<script src=\"/assets/passkey.js\" defer></script>")
    );
    assert_eq!(
        signing_in.text.matches("<script").count(),
        1,
        "{}",
        signing_in.text
    );
    let script = send(&harness.router, page("/assets/passkey.js", None)).await;
    assert_eq!(script.status, StatusCode::OK);
    assert_eq!(
        script.headers.get(header::CONTENT_TYPE).unwrap(),
        "text/javascript; charset=utf-8"
    );
    assert!(script.text.contains("navigator.credentials.get"));
}

#[tokio::test]
async fn a_post_to_a_page_from_another_origin_or_none_is_refused() {
    let harness = harness();
    let body = format!("code={ADMIN_CODE}");
    let with = |origin: Option<&str>, site: Option<&str>| {
        let mut request = Request::post("/sign-in/recovery")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        if let Some(site) = site {
            request = request.header("sec-fetch-site", site);
        }
        request.body(Body::from(body.clone())).unwrap()
    };

    for (origin, site) in [
        (Some("https://evil.example"), Some("cross-site")),
        (Some("https://evil.example"), None),
        (None, None),
        (Some("null"), None),
        (Some("null"), Some("same-origin")),
        (Some(ISSUER), Some("same-site")),
    ] {
        let refused = send(&harness.router, with(origin, site)).await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{origin:?} {site:?}");
        assert_eq!(set_cookie(&refused, SESSION), None);
    }
    // The control: the same form from the issuer's origin signs the admin in, from a browser that
    // sends no `Sec-Fetch-Site`, so the code was not used up by the refused ones.
    let signed_in = send(&harness.router, with(Some(ISSUER), None)).await;
    assert_eq!(
        signed_in.status,
        StatusCode::SEE_OTHER,
        "{}",
        signed_in.text
    );
    assert!(set_cookie(&signed_in, SESSION).is_some());
}

#[tokio::test]
async fn the_provider_endpoints_take_a_post_from_no_page() {
    let harness = harness();

    let started = send(
        &harness.router,
        post("/oauth/device_authorization", "client_id=ch", None),
    )
    .await;

    assert_eq!(started.status, StatusCode::OK, "{}", started.text);
}

#[tokio::test]
async fn a_recovery_code_signs_in_with_a_host_only_secure_cookie_until_sign_out() {
    let harness = harness();
    let answer = send(
        &harness.router,
        form(
            "/sign-in/recovery",
            &format!("code={ADMIN_CODE}&next=%2Fpeople"),
            None,
        ),
    )
    .await;

    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(location(&answer), Some("/people"));
    let (token, attributes) = set_cookie(&answer, SESSION).unwrap();
    assert_eq!(attributes, "Path=/; Secure; HttpOnly; SameSite=Lax");
    let account = send(&harness.router, page("/account", Some(&token))).await;
    assert_eq!(account.status, StatusCode::OK);
    assert!(
        account.text.contains("Signed in as Admin"),
        "{}",
        account.text
    );
    assert!(account.text.contains(&admin().to_string()));

    let signed_out = send(&harness.router, form("/sign-out", "", Some(&token))).await;
    assert_eq!(signed_out.status, StatusCode::SEE_OTHER);
    assert_eq!(set_cookie(&signed_out, SESSION).unwrap().0, "");
    let after = send(&harness.router, page("/account", Some(&token))).await;
    assert_eq!(after.status, StatusCode::SEE_OTHER);
    assert_eq!(location(&after), Some("/sign-in?next=%2Faccount"));
}

#[tokio::test]
async fn a_sign_in_never_returns_to_another_site() {
    let harness = harness();

    let answer = send(
        &harness.router,
        form(
            "/sign-in/recovery",
            &format!("code={ADMIN_CODE}&next=%2F%2Fevil.example%2F"),
            None,
        ),
    )
    .await;

    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(location(&answer), Some("/account"));
}

#[tokio::test]
async fn a_wrong_recovery_code_is_refused_and_counted_against_where_it_came_from() {
    let harness = harness();
    for _ in 0..5 {
        let refused = send(
            &harness.router,
            form("/sign-in/recovery", "code=AAAA-AAAA-AAAA-AAAA", None),
        )
        .await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST);
        assert!(refused.text.contains("matches none kept"));
    }

    let limited = send(
        &harness.router,
        form("/sign-in/recovery", &format!("code={ADMIN_CODE}"), None),
    )
    .await;

    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(set_cookie(&limited, SESSION), None);
}

/// Five wrong codes through `harness` from the client `forwarded` names, then the admin's code
/// from `then`: the answer to the last.
#[cfg(test)]
async fn after_five_wrong_codes(harness: &Harness, forwarded: &str, then: &str) -> Answer {
    let request = |code: &str, from: &str| {
        from_page(
            "POST",
            "/sign-in/recovery",
            &[],
            Some(("application/x-www-form-urlencoded", format!("code={code}"))),
            Some(from),
        )
    };
    for _ in 0..5 {
        let refused = send(&harness.router, request("AAAA-AAAA-AAAA-AAAA", forwarded)).await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    }
    send(&harness.router, request(ADMIN_CODE, then)).await
}

#[tokio::test]
async fn a_trusted_proxys_forwarded_client_is_limited_alone_and_an_untrusted_ones_header_is_ignored()
 {
    // The peer is trusted: each forwarded client has a limit of its own.
    let trusting = harness_trusting(TrustedProxies::new(vec!["192.0.2.0/24".parse().unwrap()]));
    let other_client = after_five_wrong_codes(&trusting, "198.51.100.1", "198.51.100.2").await;
    assert_eq!(other_client.status, StatusCode::SEE_OTHER);
    let same_client = after_five_wrong_codes(&trusting, "198.51.100.3", "198.51.100.3").await;
    assert_eq!(same_client.status, StatusCode::TOO_MANY_REQUESTS);

    // Trusting no proxy, the header names nobody: every try counts against the peer.
    let trusting_none = harness();
    let ignored = after_five_wrong_codes(&trusting_none, "198.51.100.1", "198.51.100.2").await;
    assert_eq!(ignored.status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn an_entry_a_proxy_could_not_have_written_stops_the_forwarded_addresses() {
    // The peer and the proxy at 203.0.113.9 are trusted; a client writing `unknown` between its
    // own made-up address and the proxy's is counted as the proxy.
    let trusting = harness_trusting(TrustedProxies::new(vec![
        "192.0.2.0/24".parse().unwrap(),
        "203.0.113.9".parse::<ProxyRange>().unwrap(),
    ]));
    let hidden = after_five_wrong_codes(
        &trusting,
        "198.51.100.1, unknown, 203.0.113.9",
        "198.51.100.2, unknown, 203.0.113.9",
    )
    .await;
    assert_eq!(hidden.status, StatusCode::TOO_MANY_REQUESTS);
    // The control: through both proxies with no such entry, the two clients are told apart.
    let told_apart = after_five_wrong_codes(
        &trusting,
        "198.51.100.3, 203.0.113.9",
        "198.51.100.4, 203.0.113.9",
    )
    .await;
    assert_eq!(told_apart.status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn an_invitation_link_asks_before_it_is_used_and_is_accepted_once() {
    let harness = harness();
    let admin = admin_session(&harness).await;
    let made = send(
        &harness.router,
        form(
            "/people/invitations",
            "name=%3Cb%3EAda%3C%2Fb%3E",
            Some(&admin),
        ),
    )
    .await;
    assert_eq!(made.status, StatusCode::OK);
    assert!(
        made.text.contains("&lt;b&gt;Ada&lt;/b&gt;"),
        "{}",
        made.text
    );
    assert!(!made.text.contains("<b>Ada"), "{}", made.text);
    let prefix = format!("{ISSUER}/invitation?token=");
    let token: String = made.text[made.text.find(&prefix).unwrap() + prefix.len()..]
        .chars()
        .take_while(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
        .collect();

    for _ in 0..2 {
        let asking = send(
            &harness.router,
            page(&format!("/invitation?token={token}"), None),
        )
        .await;
        assert_eq!(asking.status, StatusCode::OK);
        assert!(asking.text.contains(&format!("value=\"{token}\"")));
        assert_eq!(set_cookie(&asking, SESSION), None);
    }
    let accepted = send(
        &harness.router,
        form("/invitation", &format!("token={token}"), None),
    )
    .await;
    assert_eq!(accepted.status, StatusCode::OK);
    assert_eq!(
        accepted.text.matches("<li><code>").count(),
        10,
        "{}",
        accepted.text
    );
    let session = set_cookie(&accepted, SESSION).unwrap().0;
    let account = send(&harness.router, page("/account", Some(&session))).await;
    assert!(
        account.text.contains("Signed in as &lt;b&gt;Ada&lt;/b&gt;"),
        "{}",
        account.text
    );

    let again = send(
        &harness.router,
        form("/invitation", &format!("token={token}"), None),
    )
    .await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
    assert_eq!(set_cookie(&again, SESSION), None);
}

#[tokio::test]
async fn only_an_admin_reaches_the_admins_page_and_invites() {
    let harness = harness();
    let (person, admin, _) = invited(&harness, "Ada").await;

    let page_refused = send(&harness.router, page("/people", Some(&person))).await;
    assert_eq!(page_refused.status, StatusCode::FORBIDDEN);
    let invite_refused = send(
        &harness.router,
        form("/people/invitations", "name=Eve", Some(&person)),
    )
    .await;
    assert_eq!(invite_refused.status, StatusCode::FORBIDDEN);
    assert!(!invite_refused.text.contains("/invitation?token="));
    // The control: the admin reaches both.
    assert_eq!(
        send(&harness.router, page("/people", Some(&admin)))
            .await
            .status,
        StatusCode::OK
    );
    let made = send(
        &harness.router,
        form("/people/invitations", "name=Eve", Some(&admin)),
    )
    .await;
    assert!(made.text.contains("/invitation?token="), "{}", made.text);
}

#[tokio::test]
async fn an_admin_suspends_a_person_whose_session_then_signs_nobody_in_and_ends_it() {
    let harness = harness();
    let (person_session, admin, welcome) = invited(&harness, "Ada").await;
    let account = send(&harness.router, page("/account", Some(&person_session))).await;
    let start = account.text.find("subject <code>").unwrap() + "subject <code>".len();
    let subject = account.text[start..start + 36].to_owned();
    assert!(welcome.contains("Ada"));

    let suspended = send(
        &harness.router,
        form(
            "/people/suspend",
            &format!("subject={subject}"),
            Some(&admin),
        ),
    )
    .await;
    assert_eq!(suspended.status, StatusCode::OK, "{}", suspended.text);
    assert!(
        harness
            .people
            .suspended(&subject.parse().unwrap())
            .await
            .unwrap()
    );
    let after = send(&harness.router, page("/account", Some(&person_session))).await;
    assert_eq!(after.status, StatusCode::SEE_OTHER);

    let ended = send(
        &harness.router,
        form(
            "/people/unsuspend",
            &format!("subject={subject}"),
            Some(&admin),
        ),
    )
    .await;
    assert_eq!(ended.status, StatusCode::OK);
    assert!(
        !harness
            .people
            .suspended(&subject.parse().unwrap())
            .await
            .unwrap()
    );
    let unknown = send(
        &harness.router,
        form(
            "/people/suspend",
            "subject=01890000-0000-7000-8000-000000000000",
            Some(&admin),
        ),
    )
    .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
}

/// Starts a device authorization for `ch`: its device code and user code.
#[cfg(test)]
async fn device_started(harness: &Harness) -> (String, String) {
    let started = send(
        &harness.router,
        post("/oauth/device_authorization", "client_id=ch", None),
    )
    .await
    .json();
    (
        started["device_code"].as_str().unwrap().to_owned(),
        started["user_code"].as_str().unwrap().to_owned(),
    )
}

/// The token endpoint's answer to `ch` polling with `device_code`.
#[cfg(test)]
async fn poll(harness: &Harness, device_code: &str) -> Value {
    send(
        &harness.router,
        post(
            "/oauth/token",
            &format!(
                "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code&client_id=ch&device_code={device_code}"
            ),
            None,
        ),
    )
    .await
    .json()
}

#[tokio::test]
async fn a_device_is_approved_on_its_page_only_after_its_client_and_code_are_shown() {
    let harness = harness();
    let (device_code, user_code) = device_started(&harness).await;

    let signing_in = send(
        &harness.router,
        page(&format!("/device?user_code={user_code}"), None),
    )
    .await;
    assert_eq!(signing_in.status, StatusCode::SEE_OTHER);
    assert_eq!(
        location(&signing_in).map(str::to_owned),
        Some(format!("/sign-in?next=%2Fdevice%3Fuser_code%3D{user_code}"))
    );
    let admin = admin_session(&harness).await;
    let asking = send(
        &harness.router,
        page(&format!("/device?user_code={user_code}"), Some(&admin)),
    )
    .await;
    assert_eq!(asking.status, StatusCode::OK);
    assert!(asking.text.contains(&format!("value=\"{user_code}\"")));
    assert!(
        !asking.text.contains("value=\"approve\""),
        "{}",
        asking.text
    );
    harness.now.store(NOW + 5, Ordering::SeqCst);
    assert_eq!(
        poll(&harness, &device_code).await,
        json!({ "error": "authorization_pending" })
    );
    let shown = send(
        &harness.router,
        form("/device", &format!("user_code={user_code}"), Some(&admin)),
    )
    .await;
    assert_eq!(shown.status, StatusCode::OK, "{}", shown.text);
    assert!(
        shown.text.contains("The client <code>ch</code> asks"),
        "{}",
        shown.text
    );
    assert!(
        shown
            .text
            .contains(&format!("<strong>{user_code}</strong>")),
        "{}",
        shown.text
    );
    assert!(shown.text.contains("value=\"approve\""), "{}", shown.text);
    harness.now.store(NOW + 10, Ordering::SeqCst);
    assert_eq!(
        poll(&harness, &device_code).await,
        json!({ "error": "authorization_pending" })
    );

    let approved = send(
        &harness.router,
        form(
            "/device",
            &format!("user_code={user_code}&decision=approve"),
            Some(&admin),
        ),
    )
    .await;
    assert_eq!(approved.status, StatusCode::OK, "{}", approved.text);
    harness.now.store(NOW + 15, Ordering::SeqCst);
    let issued = poll(&harness, &device_code).await;
    assert_eq!(issued["token_type"], json!("Bearer"), "{issued}");
}

#[tokio::test]
async fn a_device_denied_on_its_page_gets_no_token_and_an_unknown_code_is_told() {
    let harness = harness();
    let (device_code, user_code) = device_started(&harness).await;
    let admin = admin_session(&harness).await;

    let unknown = send(
        &harness.router,
        form(
            "/device",
            "user_code=BCDF-GHJK&decision=approve",
            Some(&admin),
        ),
    )
    .await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
    assert!(unknown.text.contains("No device is waiting"));
    let denied = send(
        &harness.router,
        form(
            "/device",
            &format!("user_code={user_code}&decision=deny"),
            Some(&admin),
        ),
    )
    .await;
    assert_eq!(denied.status, StatusCode::OK);
    harness.now.store(NOW + 5, Ordering::SeqCst);
    assert_eq!(
        poll(&harness, &device_code).await,
        json!({ "error": "access_denied" })
    );
}

#[tokio::test]
async fn a_device_decision_needs_a_session() {
    let harness = harness();
    let (device_code, user_code) = device_started(&harness).await;

    let refused = send(
        &harness.router,
        form(
            "/device",
            &format!("user_code={user_code}&decision=approve"),
            None,
        ),
    )
    .await;

    assert_eq!(refused.status, StatusCode::SEE_OTHER);
    assert_eq!(location(&refused), Some("/sign-in?next=%2Fdevice"));
    harness.now.store(NOW + 5, Ordering::SeqCst);
    assert_eq!(
        poll(&harness, &device_code).await,
        json!({ "error": "authorization_pending" })
    );
}

/// A software authenticator holding one P-256 key, answering the options the pages hand out as a
/// browser would.
struct Authenticator {
    key: EcdsaKeyPair,
    id: Vec<u8>,
}

impl Authenticator {
    #[cfg(test)]
    fn new() -> Self {
        Self {
            key: EcdsaKeyPair::generate(&ECDSA_P256_SHA256_ASN1_SIGNING).unwrap(),
            id: vec![0x5a; 16],
        }
    }

    /// The client data of a ceremony of `kind` for `options`' challenge from the issuer's origin.
    #[cfg(test)]
    fn client_data(kind: &str, options: &Value) -> Vec<u8> {
        format!(
            r#"{{"type":"{kind}","challenge":"{}","origin":"{ISSUER}","crossOrigin":false}}"#,
            options["publicKey"]["challenge"].as_str().unwrap()
        )
        .into_bytes()
    }

    /// Authenticator data with UP, UV and, for a registration, the attested credential.
    #[cfg(test)]
    fn data(&self, registering: bool, sign_count: u32) -> Vec<u8> {
        let mut data = digest(&SHA256, b"login.example.com").as_ref().to_vec();
        data.push(if registering { 0x45 } else { 0x05 });
        data.extend(sign_count.to_be_bytes());
        if registering {
            data.extend([0; 16]);
            data.extend(u16::try_from(self.id.len()).unwrap().to_be_bytes());
            data.extend(&self.id);
            let point = self.key.public_key().as_ref();
            data.extend([0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20]);
            data.extend(&point[1..33]);
            data.extend([0x22, 0x58, 0x20]);
            data.extend(&point[33..65]);
        }
        data
    }

    /// What the script sends after `navigator.credentials.create()` with `options`.
    #[cfg(test)]
    fn create(&self, options: &Value) -> Value {
        let data = self.data(true, 0);
        let mut object = vec![0xa3, 0x63];
        object.extend(b"fmt");
        object.extend([0x64]);
        object.extend(b"none");
        object.push(0x67);
        object.extend(b"attStmt");
        object.push(0xa0);
        object.push(0x68);
        object.extend(b"authData");
        object.push(0x58);
        object.push(u8::try_from(data.len()).unwrap());
        object.extend(data);
        json!({
            "name": "laptop",
            "clientDataJSON": URL_SAFE_NO_PAD.encode(Self::client_data("webauthn.create", options)),
            "attestationObject": URL_SAFE_NO_PAD.encode(object),
            "transports": ["internal"],
        })
    }

    /// What the script sends after `navigator.credentials.get()` with `options`, for the person
    /// whose user handle is `user_handle`.
    #[cfg(test)]
    fn get(&self, options: &Value, user_handle: &str) -> Value {
        let client_data = Self::client_data("webauthn.get", options);
        let data = self.data(false, 1);
        let signed = [data.as_slice(), digest(&SHA256, &client_data).as_ref()].concat();
        let signature = self.key.sign(&SystemRandom::new(), &signed).unwrap();
        json!({
            "rawId": URL_SAFE_NO_PAD.encode(&self.id),
            "clientDataJSON": URL_SAFE_NO_PAD.encode(client_data),
            "authenticatorData": URL_SAFE_NO_PAD.encode(data),
            "signature": URL_SAFE_NO_PAD.encode(signature.as_ref()),
            "userHandle": user_handle,
        })
    }
}

#[tokio::test]
async fn a_person_registers_a_passkey_and_signs_in_with_it_only_in_the_browser_that_started() {
    let harness = harness();
    let (session, _, _) = invited(&harness, "Ada").await;
    let authenticator = Authenticator::new();

    let creation = send(
        &harness.router,
        script(
            "/account/passkeys/options",
            &json!({}),
            &[(SESSION, &session)],
        ),
    )
    .await;
    assert_eq!(creation.status, StatusCode::OK, "{}", creation.text);
    let creation = creation.json();
    assert_eq!(
        creation["publicKey"]["rp"]["id"],
        json!("login.example.com")
    );
    assert_eq!(creation["publicKey"]["attestation"], json!("none"));
    assert_eq!(
        creation["publicKey"]["authenticatorSelection"]["userVerification"],
        json!("required")
    );
    let user_handle = creation["publicKey"]["user"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let registered = send(
        &harness.router,
        script(
            "/account/passkeys",
            &authenticator.create(&creation),
            &[(SESSION, &session)],
        ),
    )
    .await;
    assert_eq!(registered.status, StatusCode::OK, "{}", registered.text);
    assert_eq!(registered.json(), json!({ "redirect": "/account" }));

    let request = send(
        &harness.router,
        script("/sign-in/passkey/options", &json!({}), &[]),
    )
    .await;
    assert_eq!(request.status, StatusCode::OK);
    let (ceremony, attributes) = set_cookie(&request, CEREMONY).unwrap();
    assert_eq!(
        attributes,
        "Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=300"
    );
    let request = request.json();
    let mut assertion = authenticator.get(&request, &user_handle);
    assertion["next"] = json!("/people");

    // Without the ceremony's cookie, the same response signs nobody in.
    let refused = send(&harness.router, script("/sign-in/passkey", &assertion, &[])).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert_eq!(set_cookie(&refused, SESSION), None);
    // The control: from the browser holding it, it does.
    let signed_in = send(
        &harness.router,
        script("/sign-in/passkey", &assertion, &[(CEREMONY, &ceremony)]),
    )
    .await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.text);
    assert_eq!(signed_in.json(), json!({ "redirect": "/people" }));
    let new_session = set_cookie(&signed_in, SESSION).unwrap().0;
    assert_eq!(set_cookie(&signed_in, CEREMONY).unwrap().0, "");
    let account = send(&harness.router, page("/account", Some(&new_session))).await;
    assert!(
        account.text.contains("Signed in as Ada"),
        "{}",
        account.text
    );
}

#[tokio::test]
async fn registering_a_passkey_needs_a_session() {
    let harness = harness();

    let refused = send(
        &harness.router,
        script("/account/passkeys/options", &json!({}), &[]),
    )
    .await;

    assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    // The control: signed in, the options come.
    let session = admin_session(&harness).await;
    let options = send(
        &harness.router,
        script(
            "/account/passkeys/options",
            &json!({}),
            &[(SESSION, &session)],
        ),
    )
    .await;
    assert_eq!(options.status, StatusCode::OK);
}

#[tokio::test]
async fn new_recovery_codes_replace_the_old_ones() {
    let harness = harness();
    let session = admin_session(&harness).await;

    let replaced = send(
        &harness.router,
        form("/account/recovery-codes", "", Some(&session)),
    )
    .await;

    assert_eq!(replaced.status, StatusCode::OK);
    assert_eq!(replaced.text.matches("<li><code>").count(), 10);
    let old = send(
        &harness.router,
        form("/sign-in/recovery", &format!("code={ADMIN_CODE}"), None),
    )
    .await;
    assert_eq!(old.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn looking_up_a_code_no_device_shows_is_refused_and_counted() {
    let harness = harness();
    let (_, user_code) = device_started(&harness).await;
    let admin = admin_session(&harness).await;
    for _ in 0..5 {
        let unknown = send(
            &harness.router,
            form("/device", "user_code=BCDF-GHJK", Some(&admin)),
        )
        .await;
        assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
        assert!(unknown.text.contains("No device is waiting"));
    }

    let limited = send(
        &harness.router,
        form("/device", &format!("user_code={user_code}"), Some(&admin)),
    )
    .await;

    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(!limited.text.contains("value=\"approve\""));
}

#[tokio::test]
async fn passkey_sign_ins_over_their_addresss_limit_are_answered_429_and_start_nothing() {
    let harness = harness_trusting(TrustedProxies::new(vec!["192.0.2.0/24".parse().unwrap()]));
    let start = |from: &str| {
        from_page(
            "POST",
            "/sign-in/passkey/options",
            &[],
            Some(("application/json", "{}".to_owned())),
            Some(from),
        )
    };
    // Addresses of one IPv6 /64 count as one.
    for host in 0..60 {
        let started = send(&harness.router, start(&format!("2001:db8:1:2::{host:x}"))).await;
        assert_eq!(started.status, StatusCode::OK, "{}", started.text);
    }

    let limited = send(&harness.router, start("2001:db8:1:2:ffff::1")).await;

    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(limited.headers.get(header::RETRY_AFTER).unwrap(), "300");
    assert_eq!(set_cookie(&limited, CEREMONY), None);
    // The control: the next /64 has a limit of its own.
    let other = send(&harness.router, start("2001:db8:1:3::1")).await;
    assert_eq!(other.status, StatusCode::OK);
}

/// The code verifier of RFC 7636, appendix B, and its `S256` challenge.
const PKCE: (&str, &str) = (
    "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk",
    "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
);

/// A request of `codehub-web` for `openid profile`, state `a&b` and nonce `n-1`, as a form or a
/// query writes it, with `more` after it.
#[cfg(test)]
fn authorization(redirect_uri: &str, more: &[(&str, &str)]) -> String {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("response_type", "code"),
            ("client_id", "codehub-web"),
            ("redirect_uri", redirect_uri),
            ("scope", "openid profile"),
            ("state", "a&b"),
            ("code_challenge", PKCE.1),
            ("code_challenge_method", "S256"),
            ("nonce", "n-1"),
        ])
        .extend_pairs(more)
        .finish()
}

/// The parameters a redirect to a client carries, after `uri` and `separator`.
#[cfg(test)]
fn answered(answer: &Answer, uri: &str, separator: char) -> Vec<(String, String)> {
    assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.text);
    let query = location(answer)
        .unwrap()
        .strip_prefix(uri)
        .and_then(|rest| rest.strip_prefix(separator))
        .unwrap_or_else(|| panic!("not to the client: {:?}", location(answer)));
    form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

/// `(name, value)` as [`answered`] lists it.
#[cfg(test)]
fn pair(name: &str, value: &str) -> (String, String) {
    (name.to_owned(), value.to_owned())
}

#[tokio::test]
async fn an_authorization_request_goes_through_sign_in_and_consent_to_tokens() {
    let harness = harness();
    let request = authorization(REDIRECT_URI, &[("resource", "ignored")]);

    // Nobody is signed in: the browser signs in and comes back to the same request.
    let asked = send(
        &harness.router,
        page(&format!("/authorize?{request}"), None),
    )
    .await;
    assert_eq!(asked.status, StatusCode::SEE_OTHER, "{}", asked.text);
    let next = location(&asked)
        .unwrap()
        .strip_prefix("/sign-in?next=")
        .unwrap()
        .to_owned();
    let signed_in = send(
        &harness.router,
        form(
            "/sign-in/recovery",
            &format!("code={ADMIN_CODE}&next={next}"),
            None,
        ),
    )
    .await;
    let session = set_cookie(&signed_in, SESSION).unwrap().0;
    let back = location(&signed_in).unwrap().to_owned();
    assert!(back.starts_with("/authorize?"), "{back}");

    let shown = send(&harness.router, page(&back, Some(&session))).await;
    assert_eq!(shown.status, StatusCode::OK, "{}", shown.text);
    for told in [
        "codehub-web",
        "openid",
        "profile",
        "Admin",
        "Approve",
        "Deny",
    ] {
        assert!(shown.text.contains(told), "{told}: {}", shown.text);
    }
    let policy = shown.headers.get("content-security-policy").unwrap();
    assert!(
        policy
            .to_str()
            .unwrap()
            .contains("form-action 'self' https://app.example.com;"),
        "{policy:?}"
    );

    harness.now.store(NOW + 7, Ordering::SeqCst);
    let approved = send(
        &harness.router,
        form(
            "/authorize",
            &format!(
                "{}&decision=approve",
                back.trim_start_matches("/authorize?")
            ),
            Some(&session),
        ),
    )
    .await;
    let answer = answered(&approved, REDIRECT_URI, '?');
    assert_eq!(answer.len(), 2, "{answer:?}");
    assert_eq!(answer[1], pair("state", "a&b"));
    assert_eq!(answer[0].0, "code");

    let redeemed = send(
        &harness.router,
        post(
            "/oauth/token",
            &form_urlencoded::Serializer::new(String::new())
                .extend_pairs([
                    ("grant_type", "authorization_code"),
                    ("client_id", "codehub-web"),
                    ("code", &answer[0].1),
                    ("redirect_uri", REDIRECT_URI),
                    ("code_verifier", PKCE.0),
                ])
                .finish(),
            None,
        ),
    )
    .await;
    assert_eq!(redeemed.status, StatusCode::OK, "{}", redeemed.text);
    assert!(redeemed.json()["id_token"].is_string());
    let claims = harness.signing.id_tokens().pop().unwrap();
    assert_eq!(claims.subject, admin());
    assert_eq!(claims.nonce.as_deref(), Some("n-1"));
    assert_eq!(claims.authenticated_at, Some(NOW));
    assert_eq!(claims.name.unwrap().as_str(), "Admin");
}

#[tokio::test]
async fn a_denied_request_is_told_to_the_client_and_gets_no_code() {
    let harness = harness();
    let session = admin_session(&harness).await;
    // This client's address holds a query of its own, which stays.
    let request = authorization(LOOPBACK_URI, &[]);
    let shown = send(
        &harness.router,
        page(&format!("/authorize?{request}"), Some(&session)),
    )
    .await;
    let policy = shown.headers.get("content-security-policy").unwrap();
    assert!(
        policy
            .to_str()
            .unwrap()
            .contains("form-action 'self' http:;"),
        "{policy:?}"
    );

    let denied = send(
        &harness.router,
        form(
            "/authorize",
            &format!("{request}&decision=deny"),
            Some(&session),
        ),
    )
    .await;

    assert_eq!(
        answered(&denied, LOOPBACK_URI, '&'),
        vec![pair("error", "access_denied"), pair("state", "a&b")]
    );
    // A form that decides nothing is asked again.
    let undecided = send(
        &harness.router,
        form("/authorize", &request, Some(&session)),
    )
    .await;
    assert_eq!(undecided.status, StatusCode::OK);
    assert!(undecided.text.contains("Approve"));
}

#[tokio::test]
async fn a_request_naming_no_registered_client_or_address_is_told_on_the_page_alone() {
    let harness = harness();
    let session = admin_session(&harness).await;
    for request in [
        authorization("https://evil.example/callback", &[]),
        authorization(REDIRECT_URI, &[]).replace("codehub-web", "nobody"),
        authorization(REDIRECT_URI, &[("state", "again")]),
    ] {
        let refused = send(
            &harness.router,
            page(&format!("/authorize?{request}"), Some(&session)),
        )
        .await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{request}");
        assert_eq!(location(&refused), None);
    }
    // Any other refusal goes to the client.
    let unknown_scope = authorization(REDIRECT_URI, &[]).replace("profile", "email");
    let refused = send(
        &harness.router,
        page(&format!("/authorize?{unknown_scope}"), None),
    )
    .await;
    assert_eq!(
        answered(&refused, REDIRECT_URI, '?')[0],
        pair("error", "invalid_scope")
    );
}

#[tokio::test]
async fn a_decision_from_another_origin_or_without_a_session_approves_nothing() {
    let harness = harness();
    let session = admin_session(&harness).await;
    let decision = format!("{}&decision=approve", authorization(REDIRECT_URI, &[]));

    let forged = Request::post("/authorize")
        .header(header::ORIGIN, "https://app.example.com")
        .header(header::COOKIE, format!("{SESSION}={session}"))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(decision.clone()))
        .unwrap();
    assert_eq!(
        send(&harness.router, forged).await.status,
        StatusCode::FORBIDDEN
    );
    let signed_out = send(&harness.router, form("/authorize", &decision, None)).await;
    assert!(
        location(&signed_out)
            .unwrap()
            .starts_with("/sign-in?next=%2Fauthorize"),
        "{:?}",
        location(&signed_out)
    );
    // The control: the same form from the page with the session is approved.
    let approved = send(
        &harness.router,
        form("/authorize", &decision, Some(&session)),
    )
    .await;
    assert_eq!(answered(&approved, REDIRECT_URI, '?')[0].0, "code");
}

#[tokio::test]
async fn a_request_that_lets_no_page_be_shown_is_told_what_it_lacks() {
    let harness = harness();
    let session = admin_session(&harness).await;
    let silent = format!(
        "/authorize?{}",
        authorization(REDIRECT_URI, &[("prompt", "none")])
    );

    for (session, error) in [
        (None, "login_required"),
        (Some(session.as_str()), "consent_required"),
    ] {
        let answer = send(&harness.router, page(&silent, session)).await;
        assert_eq!(
            answered(&answer, REDIRECT_URI, '?'),
            vec![pair("error", error), pair("state", "a&b")]
        );
    }
}

/// The admin signed in with a new recovery code at the sign-in page returning to `next`: the
/// session.
#[cfg(test)]
async fn signed_in_to(harness: &Harness, next: &str) -> String {
    common::give_admin_code(&harness.people);
    let mut body = form_urlencoded::Serializer::new(String::new());
    body.append_pair("next", next)
        .append_pair("code", common::ADMIN_CODE);
    let signed_in = send(
        &harness.router,
        form("/sign-in/recovery", &body.finish(), None),
    )
    .await;
    assert_eq!(location(&signed_in), Some(next), "{}", signed_in.text);
    set_cookie(&signed_in, SESSION).unwrap().0
}

/// The sign-in page's address that returns to `next` and asks a browser signed in already.
#[cfg(test)]
fn sign_in_again(next: &str) -> String {
    let next: String = form_urlencoded::byte_serialize(next.as_bytes()).collect();
    format!("/sign-in?next={next}&again=1")
}

#[tokio::test]
async fn a_request_for_a_new_sign_in_is_shown_only_after_one_for_that_very_request() {
    for asked in [("prompt", "login"), ("max_age", "10")] {
        let harness = harness();
        let old = admin_session(&harness).await;
        harness.now.store(NOW + 20, Ordering::SeqCst);
        let request = format!("/authorize?{}", authorization(REDIRECT_URI, &[asked]));

        let sent = send(&harness.router, page(&request, Some(&old))).await;
        let sign_in = location(&sent).unwrap().to_owned();
        // The page asks though the browser is signed in, and going back without signing in again
        // is sent here once more.
        let asking = send(&harness.router, page(&sign_in, Some(&old))).await;
        assert_eq!(asking.status, StatusCode::OK, "{asked:?}");
        assert!(asking.text.contains("Sign in again"), "{asked:?}");
        let (_, back) = form_urlencoded::parse(sign_in.split_once('?').unwrap().1.as_bytes())
            .into_owned()
            .next()
            .unwrap();
        assert_eq!(sign_in, sign_in_again(&back), "{asked:?}");
        let skipped = send(&harness.router, page(&back, Some(&old))).await;
        assert_eq!(location(&skipped), Some(sign_in.as_str()), "{asked:?}");
        // Nor does the request say itself that its sign-in was made.
        for claimed in ["signed_in_since=0", "signed_in_for=1", "again=1"] {
            let claiming = format!("{request}&{claimed}");
            let skipped = send(&harness.router, page(&claiming, Some(&old))).await;
            assert_eq!(location(&skipped), Some(sign_in.as_str()), "{claimed}");
        }

        // A sign-in for the request is taken, though the person then reads the page a while.
        let new = signed_in_to(&harness, &back).await;
        harness.now.store(NOW + 60, Ordering::SeqCst);
        let shown = send(&harness.router, page(&back, Some(&new))).await;
        assert_eq!(shown.status, StatusCode::OK, "{asked:?}: {}", shown.text);
        assert!(shown.text.contains("Approve"));
        // It is not one for another request, nor for this one sent again long after.
        let other = back.replace("n-1", "n-2");
        assert_ne!(other, back);
        let refused = send(&harness.router, page(&other, Some(&new))).await;
        assert_eq!(
            location(&refused),
            Some(sign_in_again(&other).as_str()),
            "{asked:?}"
        );
        harness.now.store(NOW + 20 + 601, Ordering::SeqCst);
        let late = send(&harness.router, page(&back, Some(&new))).await;
        assert_eq!(location(&late), Some(sign_in.as_str()), "{asked:?}");
    }
}

#[tokio::test]
async fn a_passkey_sign_in_answers_a_request_for_a_new_one() {
    let harness = harness();
    let (session, _, _) = invited(&harness, "Ada").await;
    let authenticator = Authenticator::new();
    let user_handle = registered(&harness, &session, &authenticator).await;
    let request = authorization(REDIRECT_URI, &[("prompt", "login")]);
    let request = format!("/authorize?{request}");

    let new = signed_in_with(&harness, &authenticator, &user_handle, &request).await;

    let shown = send(&harness.router, page(&request, Some(&new))).await;
    assert_eq!(shown.status, StatusCode::OK, "{}", shown.text);
    // The control: a sign-in for the account page is not one for the request.
    let second = Authenticator {
        id: vec![0x5b; 16],
        ..Authenticator::new()
    };
    registered(&harness, &session, &second).await;
    let other = signed_in_with(&harness, &second, &user_handle, "/account").await;
    let sent = send(&harness.router, page(&request, Some(&other))).await;
    assert_eq!(sent.status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn a_request_too_long_to_return_to_is_refused_before_the_sign_in() {
    let harness = harness();
    let request = authorization(REDIRECT_URI, &[("login_hint", "x"), ("max_age", "1")])
        .replace("n-1", &"n".repeat(4_096));

    let refused = send(
        &harness.router,
        page(&format!("/authorize?{request}"), None),
    )
    .await;

    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert!(refused.text.contains("too long"));
}

/// Registers `authenticator` through the pages for the person of `session`.
#[cfg(test)]
async fn registered(harness: &Harness, session: &str, authenticator: &Authenticator) -> String {
    let cookies = [(SESSION, session)];
    let options = script("/account/passkeys/options", &json!({}), &cookies);
    let options = send(&harness.router, options).await.json();
    let made = script(
        "/account/passkeys",
        &authenticator.create(&options),
        &cookies,
    );
    let made = send(&harness.router, made).await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.text);
    options["publicKey"]["user"]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Signs in through the pages with `authenticator`, whose person's user handle is `user_handle`,
/// at the sign-in page returning to `next`: the session.
#[cfg(test)]
async fn signed_in_with(
    harness: &Harness,
    authenticator: &Authenticator,
    user_handle: &str,
    next: &str,
) -> String {
    let options = script("/sign-in/passkey/options", &json!({}), &[]);
    let options = send(&harness.router, options).await;
    let ceremony = set_cookie(&options, CEREMONY).unwrap().0;
    let mut assertion = authenticator.get(&options.json(), user_handle);
    assertion["next"] = json!(next);
    let signed_in = send(
        &harness.router,
        script("/sign-in/passkey", &assertion, &[(CEREMONY, &ceremony)]),
    )
    .await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.text);
    set_cookie(&signed_in, SESSION).unwrap().0
}

#[tokio::test]
async fn the_account_page_lists_renames_and_deletes_passkeys() {
    let harness = harness();
    let (session, _, _) = invited(&harness, "Ada").await;
    let authenticator = Authenticator::new();
    let user_handle = registered(&harness, &session, &authenticator).await;
    let by_passkey = signed_in_with(&harness, &authenticator, &user_handle, "/account").await;
    let id = URL_SAFE_NO_PAD.encode(&authenticator.id);
    let account = || send(&harness.router, page("/account", Some(&session)));
    let listed = account().await;
    // 1_800_000_000 seconds since 1970.
    assert!(
        listed.text.contains("<li>laptop, registered on 2027-01-15"),
        "{}",
        listed.text
    );

    let renamed = format!("id={id}&name=Ada%27s+%3Cphone%3E");
    let renamed = form("/account/passkeys/rename", &renamed, Some(&session));
    let renamed = send(&harness.router, renamed).await;
    assert_eq!(location(&renamed), Some("/account"));
    assert!(
        account()
            .await
            .text
            .contains("<li>Ada&#39;s &lt;phone&gt;,")
    );
    let refused = format!("id={id}&name=+spaced");
    let refused = form("/account/passkeys/rename", &refused, Some(&session));
    assert_eq!(
        send(&harness.router, refused).await.status,
        StatusCode::BAD_REQUEST
    );

    let delete = |id: &str| {
        form(
            "/account/passkeys/delete",
            &format!("id={id}"),
            Some(&session),
        )
    };
    let unknown = send(&harness.router, delete("AAAA")).await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    let deleted = send(&harness.router, delete(&id)).await;
    assert_eq!(location(&deleted), Some("/account"));
    assert!(account().await.text.contains("You have no passkey."));
    // The browser the passkey signed in is signed out.
    let elsewhere = send(&harness.router, page("/account", Some(&by_passkey))).await;
    assert_eq!(location(&elsewhere), Some("/sign-in?next=%2Faccount"));
}

#[tokio::test]
async fn the_last_passkey_is_not_deleted_where_no_recovery_code_is_left() {
    let harness = harness();
    let admin = admin_session(&harness).await;
    let authenticator = Authenticator::new();
    registered(&harness, &admin, &authenticator).await;
    let id = URL_SAFE_NO_PAD.encode(&authenticator.id);

    let refused = form(
        "/account/passkeys/delete",
        &format!("id={id}"),
        Some(&admin),
    );
    let refused = send(&harness.router, refused).await;

    assert_eq!(refused.status, StatusCode::CONFLICT);
    assert!(refused.text.contains("last passkey"), "{}", refused.text);
    assert!(refused.text.contains("<li>laptop"), "{}", refused.text);
}

#[tokio::test]
async fn an_old_sign_in_signs_in_again_before_it_changes_what_its_person_signs_in_with() {
    let harness = harness();
    let (session, _, _) = invited(&harness, "Ada").await;
    let authenticator = Authenticator::new();
    let user_handle = registered(&harness, &session, &authenticator).await;
    let id = format!("id={}", URL_SAFE_NO_PAD.encode(&authenticator.id));
    let late = NOW + 601;
    harness.now.store(late, Ordering::SeqCst);
    let sign_in = sign_in_again("/account");

    for (path, body) in [
        ("/account/passkeys/delete", id.as_str()),
        ("/account/recovery-codes", ""),
    ] {
        let sent = send(&harness.router, form(path, body, Some(&session))).await;
        assert_eq!(location(&sent), Some(sign_in.as_str()), "{path}");
    }
    let cookies = [(SESSION, session.as_str())];
    let sent = script("/account/passkeys/options", &json!({}), &cookies);
    let sent = send(&harness.router, sent).await;
    assert_eq!(sent.status, StatusCode::FORBIDDEN);
    assert_eq!(sent.json()["redirect"], json!(sign_in));

    // The page asks though the browser is signed in, and returns to the account page.
    let asking = send(&harness.router, page(&sign_in, Some(&session))).await;
    assert_eq!(asking.status, StatusCode::OK);
    assert!(asking.text.contains("Sign in again"), "{}", asking.text);
    assert!(
        asking.text.contains("data-next=\"/account\""),
        "{}",
        asking.text
    );
    let again = signed_in_with(&harness, &authenticator, &user_handle, "/account").await;
    let codes = form("/account/recovery-codes", "", Some(&again));
    assert_eq!(send(&harness.router, codes).await.status, StatusCode::OK);
}

#[tokio::test]
async fn the_admins_page_lists_the_people_each_with_the_change_of_their_standing() {
    let harness = harness();
    let (person, admin, _) = invited(&harness, "Ada").await;
    let subject = |text: &str| {
        let start = text.find("subject <code>").unwrap() + "subject <code>".len();
        text[start..start + 36].to_owned()
    };
    let account = send(&harness.router, page("/account", Some(&person))).await;
    let ada = subject(&account.text);
    let row = |name: &str, action: &str| {
        format!(
            "<tr><td>{name}</td><td><code>{ada}</code></td><td></td><td>{}</td><td><form method=\"post\" action=\"/people/{action}\"><input type=\"hidden\" name=\"subject\" value=\"{ada}\">",
            if action == "suspend" { "" } else { "Suspended" }
        )
    };

    let listed = send(&harness.router, page("/people", Some(&admin))).await;
    assert!(
        listed.text.contains(&row("Ada", "suspend")),
        "{}",
        listed.text
    );
    assert!(listed.text.contains("<td>Admin</td>"));

    let suspend = form("/people/suspend", &format!("subject={ada}"), Some(&admin));
    let suspended = send(&harness.router, suspend).await;
    assert!(
        suspended.text.contains(&row("Ada", "unsuspend")),
        "{}",
        suspended.text
    );
    // After a suspension a person has their passkeys too, not recovery codes alone.
    assert!(
        suspended
            .text
            .contains("with a passkey they had or a recovery code")
    );
}
