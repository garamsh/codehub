//! `ch login`: against the Dex of the check services up to the prompt for the device code, since
//! the user's approval needs a browser, and against a stand-in issuer that approves at once and
//! hands out an opaque access token.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

#[cfg(test)]
pub mod common;

#[cfg(test)]
use common::{Server, User, serve};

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
