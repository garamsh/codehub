//! `ch login`: against the Dex of the check services up to the prompt for the device code, since
//! the user's approval needs a browser, and against a stand-in issuer that approves at once and
//! hands out an opaque access token.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

#[cfg(test)]
pub mod common;

#[cfg(test)]
use common::{Server, User, serve, unique};

/// Serves an issuer whose device grant is approved at once and answers `token`, and returns its
/// URL.
#[cfg(test)]
async fn issuer(token: String) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let discovery = json!({
        "device_authorization_endpoint": format!("{url}/device"),
        "token_endpoint": format!("{url}/token"),
    });
    let authorization = json!({
        "device_code": "device",
        "user_code": "CODE",
        "verification_uri": format!("{url}/verify"),
        "expires_in": 60,
        "interval": 0,
    });
    let router = Router::new()
        .route(
            "/.well-known/openid-configuration",
            get(move || async move { Json(discovery) }),
        )
        .route("/device", post(move || async move { Json(authorization) }))
        .route(
            "/token",
            post(move || async move { Json(json!({"access_token": token})) }),
        );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

#[tokio::test]
async fn logs_in_with_an_opaque_access_token() {
    let server = serve().await;
    let issuer = issuer(server.token("ada")).await;
    let ada = User::logged_out();

    let out = ada
        .ok(&["--json", "login", server.url(), "--issuer", &issuer])
        .await;

    let printed: Value = serde_json::from_str(&out).unwrap();
    // The id is the one the server gives ada's identity on every call.
    let id = server.principal_id("ada").await;
    assert_eq!(
        printed,
        json!({"id": id, "issuer": Server::ISSUER, "subject": "ada"})
    );
    let state = std::fs::read_to_string(ada.state_file()).unwrap();
    let state: Value = serde_json::from_str(&state).unwrap();
    assert_eq!(state["token"], "opaque-ada");
}

#[tokio::test]
async fn shows_a_bots_login_as_the_owners_bot() {
    const BOT: &str = "grn:root/iam/bot/0193f1d4-7c4e-7b2a-9d61-3f0c2a8e5b17";
    let server = serve().await;
    let id = server.principal_id("ada").await;
    let owner = User::logged_out();
    let bot = User::logged_out();

    let own_issuer = issuer(server.token("ada")).await;
    let bot_issuer = issuer(server.bot_token("ada", BOT)).await;

    // The control: the owner's own login names the owner alone, as before `act` was read.
    let own = owner
        .ok(&["login", server.url(), "--issuer", &own_issuer])
        .await;
    let as_bot = bot
        .ok(&["login", server.url(), "--issuer", &bot_issuer])
        .await;
    let as_json = User::logged_out()
        .ok(&["--json", "login", server.url(), "--issuer", &bot_issuer])
        .await;

    assert_eq!(
        own.trim_end(),
        format!("logged in as ada at {}, principal {id}", Server::ISSUER)
    );
    assert_eq!(
        as_bot.trim_end(),
        format!(
            "logged in as the bot {BOT} of ada at {}, principal {id}",
            Server::ISSUER
        )
    );
    let printed: Value = serde_json::from_str(&as_json).unwrap();
    assert_eq!(
        printed,
        json!({
            "id": id,
            "issuer": Server::ISSUER,
            "subject": "ada",
            "actor": {"issuer": Server::ISSUER, "subject": BOT},
        })
    );
}

#[tokio::test]
async fn stores_nothing_where_the_server_cannot_say_who_logged_in() {
    let server = serve().await;
    // The control of the test above: the same grant, with a token the server does not know.
    let issuer = issuer("opaque-stranger".to_owned()).await;
    let user = User::logged_out();

    let run = user.ch(&["login", server.url(), "--issuer", &issuer]).await;

    assert_eq!(run.code, Some(3), "{}", run.stderr);
    assert!(!user.state_file().exists());
}

/// An issuer that gives refresh tokens, `r-1`, `r-2` and so on, takes each once and revokes the
/// login where one comes again, as codehub's login module does.
#[cfg(test)]
struct Renewing {
    /// The access token of the login, and the one of every renewal.
    tokens: (String, String),
    /// How long the login's access token lasts, in seconds; a renewal's lasts an hour.
    expires_in: u64,
    /// Whether the client may not ask for `offline_access`, which is advertised still.
    refuses_offline_access: bool,
    /// The status and error every renewal is answered with, where not with tokens.
    fails_with: Mutex<Option<(StatusCode, &'static str)>>,
    /// The bodies asked with, the device authorization endpoint's and the token endpoint's.
    asked: Mutex<Vec<String>>,
    /// How many refresh tokens were given, the last of which is taken; none once revoked.
    given: Mutex<Option<usize>>,
}

#[cfg(test)]
impl Renewing {
    fn new(server: &Server, expires_in: u64) -> Self {
        Self {
            tokens: (server.token("ada"), server.token("renewed")),
            expires_in,
            refuses_offline_access: false,
            fails_with: Mutex::default(),
            asked: Mutex::default(),
            given: Mutex::new(Some(0)),
        }
    }

    /// Serves the issuer: its URL.
    async fn serve(self: &Arc<Self>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let discovery = json!({
            "device_authorization_endpoint": format!("{url}/device"),
            "token_endpoint": format!("{url}/token"),
            "scopes_supported": ["openid", "offline_access"],
        });
        let router = Router::new()
            .route(
                "/.well-known/openid-configuration",
                get(move || async move { Json(discovery) }),
            )
            .route("/device", post(Self::authorize))
            .route("/token", post(Self::token))
            .with_state(self.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        url
    }

    async fn authorize(State(issuer): State<Arc<Self>>, body: String) -> (StatusCode, Json<Value>) {
        let refused = issuer.refuses_offline_access && body.contains("offline_access");
        issuer.asked.lock().unwrap().push(body);
        if refused {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "invalid_scope"})),
            );
        }
        let authorization = json!({
            "device_code": "device",
            "user_code": "CODE",
            "verification_uri": "http://issuer.test/verify",
            "expires_in": 60,
            "interval": 0,
        });
        (StatusCode::OK, Json(authorization))
    }

    async fn token(State(issuer): State<Arc<Self>>, body: String) -> (StatusCode, Json<Value>) {
        issuer.asked.lock().unwrap().push(body.clone());
        let renews = body.starts_with("grant_type=refresh_token&");
        if renews {
            // Long enough for another run to come while this one waits.
            tokio::time::sleep(Duration::from_millis(500)).await;
            if let Some((status, error)) = *issuer.fails_with.lock().unwrap() {
                return (status, Json(json!({"error": error})));
            }
        }
        let mut given = issuer.given.lock().unwrap();
        let current = given.map(|count| format!("&refresh_token=r-{count}&"));
        if renews && !current.is_some_and(|current| body.contains(&current)) {
            *given = None;
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "invalid_grant"})),
            );
        }
        let count = given.unwrap() + 1;
        *given = Some(count);
        let (token, expires_in) = if renews {
            (&issuer.tokens.1, 3_600)
        } else {
            (&issuer.tokens.0, issuer.expires_in)
        };
        let tokens = json!({
            "access_token": token,
            "refresh_token": format!("r-{count}"),
            "expires_in": expires_in,
        });
        (StatusCode::OK, Json(tokens))
    }

    /// How many renewals were asked for.
    fn renewals(&self) -> usize {
        let asked = self.asked.lock().unwrap();
        asked
            .iter()
            .filter(|body| body.starts_with("grant_type=refresh_token&"))
            .count()
    }
}

/// A user logged in to `server` at `issuer`.
#[cfg(test)]
async fn logged_in(server: &Server, issuer: &Arc<Renewing>) -> User {
    let user = User::logged_out();
    let issuer = issuer.serve().await;
    user.ok(&["login", server.url(), "--issuer", &issuer]).await;
    user
}

/// The state `user` keeps.
#[cfg(test)]
fn state(user: &User) -> Value {
    serde_json::from_str(&std::fs::read_to_string(user.state_file()).unwrap()).unwrap()
}

#[tokio::test]
async fn runs_at_once_renew_a_token_about_to_expire_once_between_them() {
    let server = serve().await;
    let issuer = Arc::new(Renewing::new(&server, 30));
    let ada = logged_in(&server, &issuer).await;
    assert_eq!(state(&ada)["token"], "opaque-ada");
    assert_eq!(state(&ada)["refresh"]["refresh_token"], "r-1");

    let names: Vec<String> = (0..4).map(|_| unique("org")).collect();
    let create = |name: &str| {
        ada.command(&["org", "create", name])
            .spawn()
            .unwrap()
            .wait_with_output()
    };
    let (a, b, c, d) = tokio::join!(
        create(&names[0]),
        create(&names[1]),
        create(&names[2]),
        create(&names[3])
    );
    for run in [a, b, c, d] {
        let run = run.unwrap();
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
    }
    // The next run finds the renewed token, which is not due.
    ada.ok(&["org", "create", &unique("org")]).await;

    assert_eq!(issuer.renewals(), 1);
    assert_eq!(state(&ada)["token"], "opaque-renewed");
    assert_eq!(state(&ada)["refresh"]["refresh_token"], "r-2");
}

#[tokio::test]
async fn a_repository_selected_while_the_token_is_renewed_brings_no_used_refresh_token_back() {
    let server = serve().await;
    let issuer = Arc::new(Renewing::new(&server, 30));
    let ada = logged_in(&server, &issuer).await;

    let organisation = unique("org");
    let renewing = ada
        .command(&["org", "create", &organisation])
        .spawn()
        .unwrap();
    let asked = async {
        while issuer.renewals() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), asked)
        .await
        .expect("no renewal was asked for");
    ada.ok(&["use", "acme/app"]).await;
    assert!(renewing.wait_with_output().await.unwrap().status.success());

    let state = state(&ada);
    assert_eq!(state["repository"], "acme/app");
    assert_eq!(state["token"], "opaque-renewed");
    assert_eq!(state["refresh"]["refresh_token"], "r-2");
}

#[tokio::test]
async fn a_login_the_issuer_refuses_to_renew_is_forgotten() {
    let server = serve().await;
    let issuer = Arc::new(Renewing::new(&server, 30));
    let ada = logged_in(&server, &issuer).await;
    ada.ok(&["use", "acme/app"]).await;
    *issuer.given.lock().unwrap() = None;

    for renewals in [1, 1] {
        let run = ada.ch(&["org", "create", &unique("org")]).await;
        assert_eq!(run.code, Some(3), "{}", run.stderr);
        assert!(run.stderr.contains("run `ch login`"), "{}", run.stderr);
        assert_eq!(issuer.renewals(), renewals);
    }

    let state = state(&ada);
    assert_eq!(state.get("token"), None);
    assert_eq!(state.get("refresh"), None);
    // The control: what is not the login stays.
    assert_eq!(state["repository"], "acme/app");
}

#[tokio::test]
async fn a_renewal_that_fails_for_any_reason_but_invalid_grant_ends_no_login_and_is_told() {
    let server = serve().await;
    let unavailable = (StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable");
    let unknown_client = (StatusCode::UNAUTHORIZED, "invalid_client");
    let bad_request = (StatusCode::BAD_REQUEST, "invalid_request");
    // A token that has not expired yet is used as it is; without one the command fails.
    for (expires_in, answer, code) in [
        (30, unavailable, 0),
        (0, unavailable, 1),
        (30, unknown_client, 0),
        (0, unknown_client, 1),
        (30, bad_request, 0),
        (0, bad_request, 1),
    ] {
        let issuer = Arc::new(Renewing::new(&server, expires_in));
        let ada = logged_in(&server, &issuer).await;
        *issuer.fails_with.lock().unwrap() = Some(answer);

        let run = ada.ch(&["org", "create", &unique("org")]).await;

        assert_eq!(run.code, Some(code), "{answer:?}: {}", run.stderr);
        assert!(run.stderr.contains("cannot renew"), "{}", run.stderr);
        assert!(run.stderr.contains(answer.1), "{}", run.stderr);
        assert_eq!(state(&ada)["token"], "opaque-ada");
        assert_eq!(state(&ada)["refresh"]["refresh_token"], "r-1");
    }
}

#[tokio::test]
async fn logs_in_without_a_scope_the_issuer_advertises_and_refuses() {
    let server = serve().await;
    for (refuses_offline_access, scopes) in [
        (false, &["openid%20offline_access"][..]),
        (true, &["openid%20offline_access", "openid"]),
    ] {
        let issuer = Arc::new(Renewing {
            refuses_offline_access,
            ..Renewing::new(&server, 30)
        });
        logged_in(&server, &issuer).await;

        let asked = issuer.asked.lock().unwrap();
        let asked: Vec<_> = asked
            .iter()
            .filter(|body| body.starts_with("client_id="))
            .cloned()
            .collect();
        let expected: Vec<_> = scopes
            .iter()
            .map(|scope| format!("client_id=ch&scope={scope}"))
            .collect();
        assert_eq!(asked, expected);
    }
}

#[tokio::test]
async fn a_state_file_from_before_renewals_is_read_and_used() {
    let server = serve().await;
    let ada = User::logged_out();
    std::fs::create_dir_all(ada.state_file().parent().unwrap()).unwrap();
    let written = json!({"server": server.url(), "token": server.token("ada")});
    std::fs::write(ada.state_file(), written.to_string()).unwrap();

    ada.ok(&["org", "create", &unique("org")]).await;
    ada.ok(&["use", "acme/app"]).await;

    assert_eq!(state(&ada)["token"], "opaque-ada");
}

#[cfg(test)]
fn config_home() -> std::path::PathBuf {
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("ch-login-{}", std::process::id()));
    std::fs::create_dir_all(&path).unwrap();
    path
}

#[cfg(test)]
fn login(issuer: &str, config_home: &std::path::Path) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_ch"))
        .args(["login", "http://127.0.0.1:1", "--issuer", issuer])
        .env("XDG_CONFIG_HOME", config_home)
        .env_remove("HOME")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[test]
fn prompts_for_the_device_code_and_stores_nothing_until_it_is_approved() {
    let issuer = std::env::var("CODEHUB_TEST_OIDC_ISSUER")
        .unwrap_or_else(|_| panic!("CODEHUB_TEST_OIDC_ISSUER is not set; run through `make test`"));
    let home = config_home();
    let mut child = login(&issuer, &home);
    let stderr = child.stderr.take().unwrap();
    let prompt: Vec<String> = BufReader::new(stderr)
        .lines()
        .map(Result::unwrap)
        .take_while(|line| !line.is_empty())
        .take(2)
        .collect();
    child.kill().unwrap();
    child.wait().unwrap();

    let prompt = prompt.join("\n");
    assert!(prompt.contains(&issuer), "{prompt}");
    let code = prompt.lines().next().unwrap().rsplit(' ').next().unwrap();
    let (left, right) = code
        .split_once('-')
        .unwrap_or_else(|| panic!("no user code: {prompt}"));
    assert!(
        [left, right]
            .iter()
            .all(|part| part.len() == 4 && part.chars().all(char::is_alphanumeric)),
        "{prompt}"
    );
    assert!(!home.join("ch").join("state.json").exists());
}

#[test]
fn fails_with_the_other_code_where_the_issuer_cannot_be_reached() {
    let home = config_home();
    let output = login("http://127.0.0.1:1/nothing", &home)
        .wait_with_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with("ch: "), "{stderr}");
    assert!(!stderr.contains("To log in"), "{stderr}");
}
