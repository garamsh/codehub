//! garam's stack (`compose.garam.yaml`, started by `make e2e-garam`) as the end-to-end tests meet it: its
//! organisations and people, the tokens it issues, and the policies that make its decisions.
//!
//! garam's console and its platform write what these helpers write directly: a person's sign-in,
//! and the role links and entities of its policy service. Each such helper names that in its
//! documentation, so a reader sees what the test stands in for and what it exercises.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use test_support::{TestDatabase, env};

use super::{Server, TokenUser};

/// How long a request, a command or a wait for garam may take.
const BOUND: Duration = Duration::from_secs(60);

/// The audience of garam's tokens that codehub accepts.
const AUDIENCE: &str = "codehub";

/// Sent with every call to garam's api.
const CONTRACT: (&str, &str) = ("Garam-Contract-Version", "operation-authority.v1");

/// The running stack, as the variables of `make e2e-garam` and `dev/test.env` name it.
pub struct Garam {
    http: reqwest::Client,
    issuer: String,
    dir: PathBuf,
    compose: PathBuf,
    project: String,
}

/// A person garam holds: the owner of one organisation, and the tokens garam issues them.
pub struct Person {
    /// The person's GRN, which is the `sub` of their tokens.
    pub grn: String,
    /// The GRN of the organisation they own.
    pub org_grn: String,
    /// The organisation's name in garam, and so in codehub.
    pub org: String,
    /// A token for codehub's audience.
    pub token: String,
    /// A token of the same person for the audience of garam's policy service, which codehub does
    /// not accept.
    pub other_audience_token: String,
}

impl Garam {
    /// Connects to the stack `make e2e-garam` started.
    ///
    /// # Panics
    ///
    /// Panics if the variables `make e2e-garam` sets are missing, or the certificate authority
    /// cannot be read.
    pub fn running() -> Self {
        let ca = std::fs::read(env("CODEHUB_GARAM_E2E_CA")).unwrap();
        let http = reqwest::Client::builder()
            .add_root_certificate(reqwest::Certificate::from_pem(&ca).unwrap())
            .timeout(BOUND)
            .build()
            .unwrap();
        Self {
            http,
            issuer: env("CODEHUB_GARAM_E2E_ISSUER"),
            dir: PathBuf::from(env("CODEHUB_GARAM_E2E_DIR")),
            compose: PathBuf::from(env("CODEHUB_GARAM_E2E_COMPOSE")),
            project: env("CODEHUB_GARAM_E2E_PROJECT"),
        }
    }

    /// A key file the e2e harness `e2e-stack` wrote: `codehub.pem`, which garam holds the public half of, or
    /// `other.pem`, which it does not.
    pub fn key(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Starts the built `codehub` with garam as its issuer and decision point, authenticating to
    /// garam with the private key in `key` for the organisation's service principal.
    ///
    /// # Panics
    ///
    /// Panics where `Server::start` does.
    pub fn server(&self, database: &TestDatabase, key: &Path) -> Server {
        self.server_at(database, key, &env("CODEHUB_GARAM_E2E_POLICY_URL"), "garam")
    }

    /// Starts `codehub` as [`Garam::server`] does, with the directory outbox discarding what it
    /// would deliver to garam (`CODEHUB_DIRECTORY_CHANGES=none`).
    ///
    /// # Panics
    ///
    /// Panics where `Server::start` does.
    pub fn server_without_delivery(&self, database: &TestDatabase, key: &Path) -> Server {
        self.server_at(database, key, &env("CODEHUB_GARAM_E2E_POLICY_URL"), "none")
    }

    /// Starts `codehub` as [`Garam::server`] does, asking the decision point at `policy`, with the
    /// directory outbox set to `changes`.
    fn server_at(
        &self,
        database: &TestDatabase,
        key: &Path,
        policy: &str,
        changes: &str,
    ) -> Server {
        let kid = std::fs::read_to_string(self.key("codehub.kid")).unwrap();
        Server::start_with(
            database,
            vec![
                ("CODEHUB_OIDC_ISSUER", self.issuer.clone()),
                ("CODEHUB_OIDC_AUDIENCE", AUDIENCE.to_owned()),
                ("CODEHUB_AUTHORISATION", "authzen".to_owned()),
                ("CODEHUB_AUTHZEN_URL", policy.to_owned()),
                (
                    "CODEHUB_AUTHZEN_TOKEN_ENDPOINT",
                    env("CODEHUB_GARAM_E2E_TOKEN_ENDPOINT"),
                ),
                ("CODEHUB_AUTHZEN_PROFILE", "grn".to_owned()),
                (
                    "CODEHUB_AUTHZEN_CLIENT_AUTHENTICATION",
                    "private-key-jwt".to_owned(),
                ),
                ("CODEHUB_AUTHZEN_KEY_FILE", key.display().to_string()),
                ("CODEHUB_AUTHZEN_KEY_ID", kid),
                ("CODEHUB_AUTHZEN_ISSUER", self.issuer.clone()),
                ("CODEHUB_AUTHZEN_AUDIENCE", "policy".to_owned()),
                // `CODEHUB_AUTHZEN_CLIENT_ID` is left unset: the pinned garam installs codehub in
                // every organisation (garam#2085), so the default principal applies (ADR 0070).
                ("CODEHUB_DIRECTORY_CHANGES", changes.to_owned()),
                ("CODEHUB_DIRECTORY_GARAM_URL", policy.to_owned()),
                // The token endpoint and the policy service are pinned to the throwaway CA
                // (ADR 0059). `SSL_CERT_FILE` stays for the OIDC issuer, which is garam too and
                // has no setting of its own, so its keys are fetched through the system roots.
                ("CODEHUB_AUTHZEN_TOKEN_CA_FILE", env("CODEHUB_GARAM_E2E_CA")),
                ("CODEHUB_AUTHZEN_CA_FILE", env("CODEHUB_GARAM_E2E_CA")),
                ("SSL_CERT_FILE", env("CODEHUB_GARAM_E2E_CA")),
            ],
        )
    }

    /// Starts the built `codehub` as [`Garam::server`] does, with a decision point nothing listens
    /// at.
    ///
    /// # Panics
    ///
    /// Panics where `Server::start` does.
    pub fn server_without_decision_point(&self, database: &TestDatabase) -> Server {
        self.server_at(
            database,
            &self.key("codehub.pem"),
            "https://localhost:9",
            "garam",
        )
    }

    /// Starts the built `codehub` with garam as its issuer and the built-in grants deciding, for
    /// a subject the pinned policy service has no entity type for.
    ///
    /// # Panics
    ///
    /// Panics where `Server::start` does.
    pub fn server_with_built_in_grants(&self, database: &TestDatabase) -> Server {
        Server::start_with(
            database,
            vec![
                ("CODEHUB_OIDC_ISSUER", self.issuer.clone()),
                ("CODEHUB_OIDC_AUDIENCE", AUDIENCE.to_owned()),
                ("SSL_CERT_FILE", env("CODEHUB_GARAM_E2E_CA")),
            ],
        )
    }

    /// A token for codehub's audience in the shape of a bot's workspace token (garam-bot
    /// ADR 0054): `sub` the bot, `act.sub` the place, no `cnf`, expiring `expires_in` seconds
    /// from now and issued an hour before that.
    ///
    /// The test signs it with the issuer's key, whose public half codehub reads from garam's key
    /// set, so no bot is registered in garam for it.
    ///
    /// # Panics
    ///
    /// Panics if the key set or the signing key cannot be read, or `openssl` cannot sign.
    pub fn bot_token(&self, bot: &str, place: &str, expires_in: i64) -> String {
        let expires = now().checked_add_signed(expires_in).unwrap();
        self.signed(&json!({
            "iss": self.issuer, "aud": AUDIENCE, "sub": bot, "act": {"sub": place},
            "iat": expires - 3600, "exp": expires, "jti": rand_hex(8)
        }))
    }

    /// A token for codehub's audience with `subject` as its `sub` and no `act`, expiring
    /// `expires_in` seconds from now and issued an hour before that, signed as
    /// [`Garam::bot_token`] is.
    ///
    /// # Panics
    ///
    /// Panics if the key set or the signing key cannot be read, or `openssl` cannot sign.
    pub fn bearer_token(&self, subject: &str, expires_in: i64) -> String {
        let expires = now().checked_add_signed(expires_in).unwrap();
        self.signed(&json!({
            "iss": self.issuer, "aud": AUDIENCE, "sub": subject,
            "iat": expires - 3600, "exp": expires, "jti": rand_hex(8)
        }))
    }

    /// `claims` as a JWT signed with the issuer's key.
    fn signed(&self, claims: &Value) -> String {
        let jwks: Value =
            serde_json::from_slice(&std::fs::read(self.dir.join("issuer-jwks.json")).unwrap())
                .unwrap();
        let header = URL_SAFE_NO_PAD.encode(
            json!({"alg": "RS256", "kid": jwks["keys"][0]["kid"], "typ": "JWT"}).to_string(),
        );
        let claims = URL_SAFE_NO_PAD.encode(claims.to_string());
        let signing_input = format!("{header}.{claims}");
        let signature = sign(&self.key("signing.pem"), signing_input.as_bytes());
        format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(signature))
    }

    /// Runs `sql` in garam's database `database` (`garam` or `policy`) and returns its output.
    ///
    /// # Panics
    ///
    /// Panics if `docker compose` or the statement fails.
    pub fn psql(&self, database: &str, sql: &str) -> String {
        let service = if database == "policy" {
            "policy-postgres"
        } else {
            "garam-postgres"
        };
        let out = bounded("docker")
            .args(["compose", "-f"])
            .arg(&self.compose)
            .args(["-p", &self.project])
            .args(["exec", "-T", service, "psql", "-U", "garam", "-d", database])
            .args(["-v", "ON_ERROR_STOP=1", "-tAc", sql])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "psql: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    /// Creates an organisation owned by a new person, and returns the person with their tokens,
    /// holding no role link in garam's policy service.
    ///
    /// The person's sign-in is written as garam's console would write it: a user row and a
    /// session whose cookie is the opaque token this call holds. The organisation is created
    /// through garam's api as the person, and the tokens come from garam's device grant, approved
    /// as the person's session, and its RFC 8693 token exchange. Creating the organisation makes
    /// garam's platform write the owner's role link to the policy service; it is removed again,
    /// so each test decides whether the person holds one ([`Garam::make_owner`]).
    ///
    /// # Panics
    ///
    /// Panics if garam refuses a step, the platform's delivery does not finish in time, or the
    /// policy service holds no owner's role link of the organisation to remove.
    pub async fn person(&self) -> Person {
        let suffix = rand_hex(6);
        let grn = format!("grn:root/iam/user/e2e-{suffix}");
        let cookie = rand_hex(32);
        let hash = hex_sha256(cookie.as_bytes());
        self.psql(
            "garam",
            &format!(
                "INSERT INTO users (grn, nickname, created_at, updated_at) \
                 VALUES ('{grn}', 'e2e-{suffix}', now(), now()); \
                 INSERT INTO sessions (token_hash, user_grn, created_at, expires_at) \
                 VALUES ('{hash}', '{grn}', now(), now() + interval '1 hour')"
            ),
        );
        let session = format!("garam_session={cookie}");

        let org: Value = self
            .api(self.http.post(format!("{}/v1/orgs", self.issuer)))
            .header("Cookie", &session)
            .json(&json!({"name": format!("e2e {suffix}")}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let org_grn = org["grn"].as_str().unwrap().to_owned();
        let name = org_grn.rsplit('/').next().unwrap().to_owned();
        self.wait_for_delivery();
        self.remove_platform_owner_link(&org_grn);

        let device: Value = self
            .http
            .post(format!("{}/v1/auth/device", self.issuer))
            .form(&[("client_id", "garam-cli")])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let approved = self
            .api(
                self.http
                    .post(format!("{}/v1/auth/device/approval", self.issuer)),
            )
            .header("Cookie", &session)
            .json(&json!({"userCode": device["user_code"], "approve": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(approved.status(), 204, "garam refused the approval");
        tokio::time::sleep(Duration::from_secs(
            device["interval"].as_u64().unwrap_or(1),
        ))
        .await;
        let session_token = self
            .token(
                "/v1/auth/device/token",
                &[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("client_id", "garam-cli"),
                    ("device_code", device["device_code"].as_str().unwrap()),
                ],
            )
            .await;
        Person {
            token: self.exchange(&session_token, AUDIENCE).await,
            other_audience_token: self.exchange(&session_token, "policy").await,
            grn,
            org_grn,
            org: name,
        }
    }

    /// Removes the owner's role link that garam's platform wrote to the policy service when it
    /// created the organisation `org_grn`, through the policy service's own `DeletePolicy` as the
    /// platform, which may remove a link it wrote. The link is found by the name the platform
    /// gives it.
    ///
    /// # Panics
    ///
    /// Panics if the policy service holds no such link, or does not answer with gRPC status 0.
    fn remove_platform_owner_link(&self, org_grn: &str) {
        let link = self.psql(
            "policy",
            &format!(
                "SELECT grn FROM policies WHERE org_grn = '{org_grn}' AND name = 'role link owner'"
            ),
        );
        assert!(
            !link.is_empty() && !link.contains('\n'),
            "the policy service holds no single owner's role link of {org_grn}: {link:?}"
        );
        self.grpc(
            "DeletePolicy",
            &[string(2, org_grn), string(3, &link)].concat(),
        );
    }

    /// Makes `person` the owner of their organisation in garam's policy service.
    ///
    /// garam's platform writes this role link when it creates an organisation, and
    /// [`Garam::person`] removes that one; this stand-in writes it back through the policy
    /// service's own `CreatePolicy` and `ActivatePolicy`, as the platform, signing the call as the
    /// platform does.
    ///
    /// # Panics
    ///
    /// Panics if the policy service does not answer both calls with gRPC status 0.
    pub fn make_owner(&self, person: &Person) {
        let principal = [string(1, "Iam::User"), string(2, &person.grn)].concat();
        let resource = [string(1, "Iam::Org"), string(2, &person.org_grn)].concat();
        let role_link = [
            varint(1, 1),
            varint(2, 1),
            message(3, &principal),
            message(4, &resource),
        ]
        .concat();
        self.policy(&person.org, "owner", &message(1, &role_link), None);
    }

    /// Forbids every write under `src` in `person`'s organisation, and nothing else.
    ///
    /// A guardrail the platform's console would write; written here through `CreatePolicy` and
    /// `ActivatePolicy` as the platform, with the owner as the writer. The text is garam's own test of the path context.
    ///
    /// # Panics
    ///
    /// Panics where [`Garam::make_owner`] does.
    pub fn forbid_writes_under_src(&self, person: &Person) {
        let guardrail = r#"forbid ( principal, action == Codehub::Action::"repo.write", resource ) when { context has path && (context.path == "src" || context.path like "src/*") };"#;
        self.policy(
            &person.org,
            "no-src",
            &string(2, guardrail),
            Some(&person.grn),
        );
    }

    /// Creates and activates the policy `name` with `body` in the organisation `org`, as the
    /// platform. Only a role link is written without a writer; any other policy names the person
    /// `writer`, who must hold the right to write it.
    fn policy(&self, org: &str, name: &str, body: &[u8], writer: Option<&str>) {
        let writer = writer.map_or_else(Vec::new, |grn| {
            message(1, &[string(1, "Iam::User"), string(2, grn)].concat())
        });
        let id = format!("grn:{org}/iam/policy/codehub-e2e-{name}");
        let org_grn = format!("grn:root/iam/org/{org}");
        let create = [
            writer.clone(),
            string(2, &org_grn),
            string(3, &id),
            string(4, &format!("codehub-e2e-{name}")),
            message(5, body),
        ]
        .concat();
        self.grpc("CreatePolicy", &create);
        self.grpc(
            "ActivatePolicy",
            &[writer, string(2, &org_grn), string(3, &id)].concat(),
        );
    }

    /// One gRPC call to the policy service as the platform, which the service accepts for a JWT
    /// signed with the key whose public half is the issuer's.
    ///
    /// The call is made with `curl`, because the status arrives in a trailer.
    fn grpc(&self, method: &str, message: &[u8]) {
        let now = now();
        let jwt = self.signed(&json!({
            "iss": self.issuer, "aud": "policy", "sub": "platform",
            "iat": now, "exp": now + 120, "jti": rand_hex(8)
        }));

        let mut frame = vec![0];
        frame.extend(u32::try_from(message.len()).unwrap().to_be_bytes());
        frame.extend(message);
        let call = rand_hex(6);
        let scratch = self.dir.join(format!("frame-{call}"));
        std::fs::write(&scratch, frame).unwrap();
        let trailers = self.dir.join(format!("trailers-{call}"));
        let url = format!(
            "{}/garam.policy.v1.PolicyService/{method}",
            env("CODEHUB_GARAM_E2E_POLICY_URL")
        );
        let out = bounded("curl")
            .args(["-sS", "--max-time", &BOUND.as_secs().to_string()])
            .args(["--http2", "--cacert"])
            .arg(env("CODEHUB_GARAM_E2E_CA"))
            .args(["-H", "content-type: application/grpc", "-H", "te: trailers"])
            .args(["-H", &format!("authorization: Bearer {jwt}")])
            .arg("--data-binary")
            .arg(format!("@{}", scratch.display()))
            .arg("-D")
            .arg(&trailers)
            .args(["-o", "/dev/null", &url])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "the policy service refused {method}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let headers = std::fs::read_to_string(&trailers).unwrap();
        let status = headers
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("grpc-status:")
                    .map(|s| s.trim().to_owned())
            })
            .unwrap_or_default();
        assert_eq!(
            status, "0",
            "{method} answered gRPC status {status}:\n{headers}"
        );
    }

    /// Whether garam's policy service holds the entity of the repository `id` in the organisation
    /// `org`, which codehub's directory outbox delivers once a repository is created.
    ///
    /// # Panics
    ///
    /// Panics where [`Garam::psql`] does.
    pub fn holds_repository(&self, org: &str, id: u64) -> bool {
        let grn = format!("grn:{org}/codehub/repo/{id}");
        self.psql(
            "policy",
            &format!(
                "SELECT count(*) FROM entities WHERE entity_id = '{grn}' AND document IS NOT NULL"
            ),
        ) == "1"
    }

    /// Waits, for the bound, until garam holds the repository `id` of `org`.
    ///
    /// # Panics
    ///
    /// Panics if it does not within the bound.
    pub fn wait_for_repository(&self, org: &str, id: u64) {
        let deadline = Instant::now() + BOUND;
        while !self.holds_repository(org, id) {
            assert!(
                Instant::now() < deadline,
                "garam did not hold repository {id} of {org} after the bound"
            );
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// Creates the repository `organisation/name` as `owner`, and returns its identity. Creation
    /// answers once the outbox's delivery wait elapses whether or not garam has the repository,
    /// so this waits until it does: a step that depends on garam knowing the repository waits on
    /// that.
    ///
    /// # Panics
    ///
    /// Panics if the creation fails or garam does not hold the repository within the bound.
    pub async fn create_repository(&self, owner: &TokenUser, org: &str, name: &str) -> u64 {
        let out = owner
            .ok(&["--json", "repo", "create", &format!("{org}/{name}")])
            .await;
        let created: Value = serde_json::from_str(&out).unwrap();
        let id = created["id"].as_u64().unwrap();
        self.wait_for_repository(org, id);
        id
    }

    /// Waits until garam's platform has delivered every entity it holds to the policy service.
    fn wait_for_delivery(&self) {
        let deadline = Instant::now() + BOUND;
        while self.psql("garam", "SELECT count(*) FROM policy_outbox") != "0" {
            assert!(
                Instant::now() < deadline,
                "the outbox still held entities after the bound"
            );
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// `request` with the header garam's api requires.
    fn api(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        request.header(CONTRACT.0, CONTRACT.1)
    }

    /// The access token of a form post to garam's issuer at `path`.
    async fn token(&self, path: &str, form: &[(&str, &str)]) -> String {
        let response = self
            .http
            .post(format!("{}{path}", self.issuer))
            .form(form)
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success(), "garam refused {path}");
        let body: Value = response.json().await.unwrap();
        body["access_token"].as_str().unwrap().to_owned()
    }

    /// A token of the same person for `audience`, by RFC 8693 token exchange.
    async fn exchange(&self, subject_token: &str, audience: &str) -> String {
        self.token(
            "/oauth/token",
            &[
                (
                    "grant_type",
                    "urn:ietf:params:oauth:grant-type:token-exchange",
                ),
                ("subject_token", subject_token),
                (
                    "subject_token_type",
                    "urn:ietf:params:oauth:token-type:access_token",
                ),
                ("audience", audience),
            ],
        )
        .await
    }
}

/// `program` run under `timeout` for the bound, so a stalled command fails the test instead of
/// hanging it.
fn bounded(program: &str) -> Command {
    let mut command = Command::new("timeout");
    command.arg(BOUND.as_secs().to_string()).arg(program);
    command
}

/// Seconds since the Unix epoch.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// `n` random bytes in hex.
fn rand_hex(n: usize) -> String {
    let out = bounded("openssl")
        .args(["rand", "-hex", &n.to_string()])
        .output()
        .unwrap();
    assert!(out.status.success(), "openssl could not make random bytes");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// The SHA-256 of `bytes` in hex.
fn hex_sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut out, b| {
            write!(out, "{b:02x}").unwrap();
            out
        })
}

/// The RS256 signature of `input` by the private key in `key`.
fn sign(key: &Path, input: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    use std::process::Stdio;
    let mut child = bounded("openssl")
        .args(["dgst", "-sha256", "-sign"])
        .arg(key)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "openssl could not sign");
    out.stdout
}

/// A protobuf varint.
fn encode_varint(mut n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while n >= 0x80 {
        out.push(u8::try_from(n & 0x7f).unwrap() | 0x80);
        n >>= 7;
    }
    out.push(u8::try_from(n).unwrap());
    out
}

/// Field `number` as a varint.
fn varint(number: u64, value: u64) -> Vec<u8> {
    [encode_varint(number << 3), encode_varint(value)].concat()
}

/// Field `number` as an embedded message or bytes.
fn message(number: u64, body: &[u8]) -> Vec<u8> {
    [
        encode_varint(number << 3 | 2),
        encode_varint(body.len() as u64),
        body.to_vec(),
    ]
    .concat()
}

/// Field `number` as a string.
fn string(number: u64, value: &str) -> Vec<u8> {
    message(number, value.as_bytes())
}
