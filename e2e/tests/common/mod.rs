//! The built `codehub`, `codehub-runner` and `ch` binaries, the database `codehub` runs against, the approval of a
//! device code at Dex, and the federated mode: `codehub` verifying tokens by introspection at
//! Keycloak and asking Cerbos for decisions, and `ch` presenting a token from a file.
//!
//! Every helper panics when something is not as expected, as a failed assertion does. Every wait
//! is bounded.

#[cfg(test)]
pub mod garam;

use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

pub use test_support::{ChUser, Run, TestDatabase, env, keycloak_token, unique};
use test_support::{TokenEndpoint, introspection_settings, pairs, token_endpoint};

/// The audience `codehub` accepts: the client `ch`, to which Dex issues the device grant's token.
const AUDIENCE: &str = "ch";

/// How long a start, a shutdown, a login or one run of `ch` may take.
const BOUND: Duration = Duration::from_secs(60);

/// The path of the built binary `name`, which sits in the nearest directory above the running
/// test that holds it (`target/debug`, whether the test lies in `deps` or in `build/<package>`).
///
/// # Panics
///
/// Panics, naming the build command, if the binary is not there.
pub fn binary(name: &str) -> PathBuf {
    let test = std::env::current_exe().unwrap();
    let found = test
        .ancestors()
        .skip(1)
        .map(|directory| directory.join(name))
        .find(|path| path.is_file());
    found.unwrap_or_else(|| {
        panic!(
            "{name} is missing above {}; build it with `cargo build --locked -p codehub -p ch -p codehub-runner -p job-agent`",
            test.display()
        )
    })
}

/// A started `codehub` process, killed when dropped.
pub struct Server(test_support::Server);

impl Server {
    /// Starts the built `codehub` against `database` and Dex, and waits for the line that names
    /// its address.
    ///
    /// # Panics
    ///
    /// Panics if the process does not print that line within the bound.
    pub fn start(database: &TestDatabase) -> Self {
        Self(test_support::Server::start(
            &binary("codehub"),
            database,
            AUDIENCE,
        ))
    }

    /// Starts the built `codehub` in introspection mode against Keycloak, with the built-in
    /// grants.
    ///
    /// # Panics
    ///
    /// Panics where [`Server::start`] does.
    pub fn start_introspection(database: &TestDatabase) -> Self {
        Self::start_with(database, introspection_settings())
    }

    /// Starts the built `codehub` verifying JWTs offline against Keycloak's keys, for the
    /// audience `codehub`, with the built-in grants.
    ///
    /// # Panics
    ///
    /// Panics where [`Server::start`] does.
    pub fn start_oidc(database: &TestDatabase) -> Self {
        Self::start_with(
            database,
            vec![
                ("CODEHUB_OIDC_ISSUER", env("CODEHUB_TEST_KEYCLOAK_ISSUER")),
                (
                    "CODEHUB_OIDC_AUDIENCE",
                    env("CODEHUB_TEST_KEYCLOAK_AUDIENCE"),
                ),
            ],
        )
    }

    /// Starts the built `codehub` verifying JWTs offline against Keycloak's keys, as
    /// [`Server::start_oidc`] does, with the runner settings short: a claim held for one second,
    /// a heartbeat every second and a lease of three.
    ///
    /// # Panics
    ///
    /// Panics where [`Server::start`] does.
    pub fn start_runners(database: &TestDatabase) -> Self {
        Self::start_with(
            database,
            vec![
                ("CODEHUB_OIDC_ISSUER", env("CODEHUB_TEST_KEYCLOAK_ISSUER")),
                (
                    "CODEHUB_OIDC_AUDIENCE",
                    env("CODEHUB_TEST_KEYCLOAK_AUDIENCE"),
                ),
                ("CODEHUB_RUNNER_CLAIM_HOLD", "1".to_owned()),
                ("CODEHUB_RUNNER_HEARTBEAT_INTERVAL", "1".to_owned()),
                ("CODEHUB_RUNNER_LEASE", "3".to_owned()),
            ],
        )
    }

    /// Starts the built `codehub` verifying JWTs offline against Keycloak's keys, as
    /// [`Server::start_oidc`] does, issuing registry tokens (ADR 0053) with the key and key id the
    /// e2e harness `e2e-stack` wrote into `keys`, on the port the registry's token realm names.
    ///
    /// # Panics
    ///
    /// Panics where [`Server::start`] does, or if a key file cannot be read.
    pub fn start_registry(database: &TestDatabase, keys: &Path) -> Self {
        Self::start_with(
            database,
            vec![
                ("CODEHUB_OIDC_ISSUER", env("CODEHUB_TEST_KEYCLOAK_ISSUER")),
                (
                    "CODEHUB_OIDC_AUDIENCE",
                    env("CODEHUB_TEST_KEYCLOAK_AUDIENCE"),
                ),
                (
                    "CODEHUB_LISTEN",
                    format!("127.0.0.1:{}", env("CODEHUB_TEST_REGISTRY_REALM_PORT")),
                ),
                (
                    "CODEHUB_REGISTRY_ISSUER",
                    env("CODEHUB_TEST_REGISTRY_ISSUER"),
                ),
                (
                    "CODEHUB_REGISTRY_SERVICE",
                    env("CODEHUB_TEST_REGISTRY_SERVICE"),
                ),
                ("CODEHUB_REGISTRY_URL", env("CODEHUB_TEST_REGISTRY_URL")),
                (
                    "CODEHUB_REGISTRY_KEY_FILE",
                    keys.join("registry.pem").display().to_string(),
                ),
                (
                    "CODEHUB_REGISTRY_KEY_ID",
                    std::fs::read_to_string(keys.join("registry.kid")).unwrap(),
                ),
            ],
        )
    }

    /// Starts the built `codehub` in introspection mode with Cerbos deciding every request: the
    /// external mode. The decision point's client obtains its tokens by `private_key_jwt` from the
    /// token endpoint returned beside the server, which is kept for as long as the server runs.
    ///
    /// # Panics
    ///
    /// Panics where [`Server::start`] does.
    pub async fn start_external(database: &TestDatabase) -> (TokenEndpoint, Self) {
        let tokens = TokenEndpoint::start("codehub-{organisation}").await;
        let key_file =
            Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{}.pem", unique("authzen-key")));
        let mut settings = introspection_settings();
        settings.extend([
            ("CODEHUB_AUTHORISATION", "authzen".to_owned()),
            ("CODEHUB_AUTHZEN_URL", env("CODEHUB_TEST_AUTHZEN_URL")),
        ]);
        settings.extend(tokens.authzen_settings(&key_file));
        (tokens, Self::start_with(database, settings))
    }

    /// Starts the built `codehub` with `settings` set after the check environment's.
    ///
    /// # Panics
    ///
    /// Panics where [`Server::start`] does.
    pub fn start_with(database: &TestDatabase, settings: Vec<(&'static str, String)>) -> Self {
        Self(test_support::Server::start_with(
            &binary("codehub"),
            database,
            &pairs(&settings),
        ))
    }

    /// Sends SIGTERM to the process and returns how it exited.
    ///
    /// # Panics
    ///
    /// Panics if the signal cannot be sent or the process is still running after the bound.
    pub fn terminate(&mut self) -> ExitStatus {
        self.0.signal("TERM")
    }
}

impl Deref for Server {
    type Target = test_support::Server;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for Server {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// The principal `ch login --json` prints: its id, and the identity the token was verified as.
#[derive(Deserialize)]
pub struct Principal {
    /// The principal's id, which `ch member add` and `ch runner register` name.
    pub id: String,
    /// The issuer URL.
    pub issuer: String,
    /// The subject at that issuer, which Dex makes opaque.
    pub subject: String,
}

/// The id of the principal `token` names at the server answering on `base`, as
/// `GET /v1/principal` answers it.
///
/// # Panics
///
/// Panics if the server does not answer it.
pub async fn principal_id(base: &str, token: &str) -> String {
    let answer = reqwest::Client::builder()
        .timeout(BOUND)
        .build()
        .unwrap()
        .get(format!("{base}/v1/principal"))
        .bearer_auth(token.trim())
        .send()
        .await
        .unwrap();
    assert!(
        answer.status().is_success(),
        "GET /v1/principal: {}",
        answer.status()
    );
    let body: serde_json::Value = answer.json().await.unwrap();
    body["id"].as_str().unwrap().to_owned()
}

/// One user of `ch`: a configuration directory of its own, and the Dex account it logs in as.
pub struct User {
    name: String,
    ch: ChUser,
}

impl Deref for User {
    type Target = ChUser;

    fn deref(&self) -> &Self::Target {
        &self.ch
    }
}

impl User {
    /// A user whose Dex account is `<name>@example.test`, with no state yet.
    ///
    /// # Panics
    ///
    /// Panics if the directory cannot be created.
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            ch: ChUser::new(
                &binary("ch"),
                Path::new(env!("CARGO_TARGET_TMPDIR")),
                &format!("e2e-{name}"),
            ),
        }
    }

    /// Creates the organisation `org` and its repository `repo`, and selects the repository.
    ///
    /// # Panics
    ///
    /// Panics if a step fails.
    pub async fn create_repository(&self, org: &str, repo: &str) {
        self.ok(&["org", "create", org]).await;
        self.ok(&["repo", "create", &format!("{org}/{repo}")]).await;
        self.ok(&["use", &format!("{org}/{repo}")]).await;
    }

    /// Stages `content` at `path` in the draft `draft`, and returns the run.
    ///
    /// # Panics
    ///
    /// Panics if the file cannot be written.
    pub async fn put(&self, draft: &str, path: &str, content: &str) -> Run {
        let file = self.home().join(unique("upload"));
        std::fs::write(&file, content).unwrap();
        self.ch(&["put", path, file.to_str().unwrap(), "--draft", draft])
            .await
    }

    /// Stages `content` at `path` in the draft `draft` and expects it to succeed.
    ///
    /// # Panics
    ///
    /// Panics if `ch put` exits with anything but 0.
    pub async fn stage(&self, draft: &str, path: &str, content: &str) {
        let run = self.put(draft, path, content).await;
        assert_eq!(run.code, Some(0), "ch put {path}: {}", run.stderr);
    }

    /// Logs in at `server` with the device grant: reads the code `ch login` prints, approves it
    /// at Dex with this user's e-mail and password, and waits for `ch` to exit 0.
    ///
    /// # Panics
    ///
    /// Panics if the prompt, the approval or the exit is not as expected.
    pub async fn login(&self, server: &Server) -> Principal {
        let issuer = env("CODEHUB_TEST_OIDC_ISSUER");
        let mut child = self
            .command(&["login", &server.base, "--issuer", &issuer, "--json"])
            .spawn()
            .unwrap();
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let mut stdout = child.stdout.take().unwrap();
        let flow = async {
            let mut prompt = String::new();
            stderr.read_line(&mut prompt).await.unwrap();
            self.approve(&prompt).await;
            let mut out = String::new();
            let mut err = String::new();
            stdout.read_to_string(&mut out).await.unwrap();
            stderr.read_to_string(&mut err).await.unwrap();
            let status = child.wait().await.unwrap();
            (status, out, err)
        };
        let (status, out, err) = tokio::time::timeout(BOUND, flow)
            .await
            .unwrap_or_else(|_| panic!("{}'s login did not finish within the bound", self.name));
        assert!(status.success(), "ch login: {err}");
        serde_json::from_str(&out).unwrap_or_else(|_| panic!("ch login printed {out}"))
    }

    /// Approves the device code in `prompt` (`To log in, open <uri> and enter the code <code>`)
    /// by submitting Dex's code form and then its local login form.
    async fn approve(&self, prompt: &str) {
        let (uri, code) = prompt
            .trim()
            .strip_prefix("To log in, open ")
            .and_then(|rest| rest.split_once(" and enter the code "))
            .unwrap_or_else(|| panic!("not a device-code prompt: {prompt}"));
        let password = env(&format!(
            "CODEHUB_TEST_OIDC_PASSWORD_{}",
            self.name.to_uppercase()
        ));
        let http = reqwest::Client::builder()
            .cookie_store(true)
            .timeout(BOUND)
            .build()
            .unwrap();
        let login = http
            .post(format!("{uri}/auth/verify_code"))
            .form(&[("user_code", code)])
            .send()
            .await
            .unwrap();
        assert!(login.status().is_success(), "Dex refused the code {code}");
        let page = login.url().clone();
        let approved = http
            .post(page)
            .form(&[
                ("login", format!("{}@example.test", self.name)),
                ("password", password),
            ])
            .send()
            .await
            .unwrap();
        assert!(
            approved.status().is_success(),
            "Dex refused {}'s login",
            self.name
        );
    }
}

/// A user of `ch` who presents a token from a file at one server, with no `ch login`.
pub struct TokenUser {
    ch: ChUser,
    server: String,
    token_file: PathBuf,
}

impl TokenUser {
    /// A user of `server` whose token file holds a Keycloak token of `user` (`alice`, `bob`)
    /// from the password grant of `client` (`TEST`, `OTHER`, `UPSTREAM`).
    ///
    /// # Panics
    ///
    /// Panics if Keycloak refuses the token or the file cannot be written.
    pub async fn new(server: &Server, client: &str, user: &str) -> Self {
        Self::with_token(server, user, &keycloak_token(client, user).await)
    }

    /// A user of `server` named `name` whose token file holds `token`.
    ///
    /// # Panics
    ///
    /// Panics if the file cannot be written.
    pub fn with_token(server: &Server, name: &str, token: &str) -> Self {
        let ch = ChUser::new(
            &binary("ch"),
            Path::new(env!("CARGO_TARGET_TMPDIR")),
            &format!("e2e-{name}"),
        );
        let token_file = ch.home().join("token");
        std::fs::write(&token_file, token).unwrap();
        Self {
            ch,
            server: server.base.clone(),
            token_file,
        }
    }

    /// The token the file holds.
    ///
    /// # Panics
    ///
    /// Panics if the file cannot be read.
    pub fn token(&self) -> String {
        std::fs::read_to_string(&self.token_file).unwrap()
    }

    /// The file `ch` keeps its state in.
    pub fn state_file(&self) -> PathBuf {
        self.ch.state_file()
    }

    /// The id of the principal this user's token names.
    ///
    /// # Panics
    ///
    /// Panics if the server does not answer it.
    pub async fn principal_id(&self) -> String {
        principal_id(&self.server, &self.token()).await
    }

    /// Runs `ch` with the server, the token file and `extra` global arguments, then `arguments`.
    async fn run(&self, extra: &[&str], arguments: &[&str]) -> Run {
        let mut all = vec![
            "--server",
            &self.server,
            "--token-file",
            self.token_file.to_str().unwrap(),
        ];
        all.extend(extra);
        all.extend(arguments);
        self.ch.ch(&all).await
    }

    /// Runs `ch` with the server and the token file, then `arguments`.
    ///
    /// # Panics
    ///
    /// Panics if `ch` cannot be started or does not finish within the bound.
    pub async fn ch(&self, arguments: &[&str]) -> Run {
        self.run(&[], arguments).await
    }

    /// Runs `ch` as [`TokenUser::ch`] does, with `dir` as its working directory: a view's.
    ///
    /// # Panics
    ///
    /// Panics if `ch` cannot be started or does not finish within the bound.
    pub async fn ch_in(&self, dir: &Path, arguments: &[&str]) -> Run {
        let mut all = vec![
            "--server",
            &self.server,
            "--token-file",
            self.token_file.to_str().unwrap(),
        ];
        all.extend(arguments);
        let mut command = self.ch.command(&all);
        command.current_dir(dir);
        finish(command, arguments).await
    }

    /// Runs `ch` with `arguments` alone, the server and the token file named by `CH_SERVER` and
    /// `CH_TOKEN_FILE`, as a harness starts it.
    ///
    /// # Panics
    ///
    /// Panics if `ch` cannot be started or does not finish within the bound.
    pub async fn ch_from_environment(&self, arguments: &[&str]) -> Run {
        let mut command = self.ch.command(arguments);
        command
            .env("CH_SERVER", &self.server)
            .env("CH_TOKEN_FILE", &self.token_file)
            .env_remove("CH_TOKEN_ENV")
            .env_remove("CH_EXCHANGE_ENDPOINT");
        finish(command, arguments).await
    }

    /// Writes `token` over the token file, as a harness renews it.
    ///
    /// # Panics
    ///
    /// Panics if the file cannot be written.
    pub fn renew(&self, token: &str) {
        std::fs::write(&self.token_file, token).unwrap();
    }

    /// The user's own directory.
    #[must_use]
    pub fn home(&self) -> &Path {
        self.ch.home()
    }

    /// Runs `ch` as [`TokenUser::ch`] does, expects exit 0 and returns its stdout as text.
    ///
    /// # Panics
    ///
    /// Panics if `ch` exits with anything else.
    pub async fn ok(&self, arguments: &[&str]) -> String {
        let run = self.ch(arguments).await;
        assert_eq!(run.code, Some(0), "ch {arguments:?}: {}", run.stderr);
        run.out()
    }

    /// Runs `ch` as [`TokenUser::ch`] does, exchanging the token at Keycloak for one for the
    /// audience `codehub`, as the `codehub-exchange` client.
    ///
    /// # Panics
    ///
    /// Panics if `ch` cannot be started or does not finish within the bound.
    pub async fn ch_exchanging(&self, arguments: &[&str]) -> Run {
        let endpoint = token_endpoint();
        let client = env("CODEHUB_TEST_KEYCLOAK_EXCHANGE_CLIENT_ID");
        let secret = env("CODEHUB_TEST_KEYCLOAK_EXCHANGE_CLIENT_SECRET");
        let extra = [
            "--exchange-endpoint",
            &endpoint,
            "--exchange-audience",
            "codehub",
            "--exchange-client-id",
            &client,
            "--exchange-client-secret",
            &secret,
        ];
        self.run(&extra, arguments).await
    }

    /// Runs `ch put` of `content` at `path` in the draft `draft`.
    ///
    /// # Panics
    ///
    /// Panics if the file cannot be written.
    pub async fn put(&self, draft: &str, path: &str, content: &str) -> Run {
        let file = self.ch.home().join(unique("upload"));
        std::fs::write(&file, content).unwrap();
        self.ch(&["put", path, file.to_str().unwrap(), "--draft", draft])
            .await
    }

    /// Stages `content` at `path` in the draft `draft` and expects it to succeed.
    ///
    /// # Panics
    ///
    /// Panics if the file cannot be written or `ch put` exits with anything but 0.
    pub async fn stage(&self, draft: &str, path: &str, content: &str) {
        let run = self.put(draft, path, content).await;
        assert_eq!(run.code, Some(0), "ch put {path}: {}", run.stderr);
    }
}

/// Runs `command`, `ch` with `arguments`, to its end within the bound.
async fn finish(mut command: tokio::process::Command, arguments: &[&str]) -> Run {
    let child = command.spawn().unwrap();
    let output = tokio::time::timeout(BOUND, child.wait_with_output())
        .await
        .unwrap_or_else(|_| panic!("ch {arguments:?} did not finish within the bound"))
        .unwrap();
    Run {
        code: output.status.code(),
        stdout: output.stdout,
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}
