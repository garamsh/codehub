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
    ADMIN_CODE, Answer, Harness, ISSUER, NOW, admin, harness, harness_trusting, post, send,
};
use login::port::driven::provider::suspensions::Suspensions as _;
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
