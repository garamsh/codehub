//! What a scenario runs against: a fresh database and bucket, started `codehub` replicas, and
//! tokens from Keycloak. Everything the harness creates is named `loadtest` and removed at the
//! end.

use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::Url;
use rusty_s3::{Credentials, S3Action, UrlStyle};
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

use crate::Failure;
use crate::logs::{self, Sink};

/// How long a start or a request to a service may take.
const BOUND: Duration = Duration::from_secs(60);

/// The value of the environment variable `name`, which `dev/test.env` sets.
///
/// # Errors
///
/// Fails where it is not set.
pub fn env(name: &str) -> Result<String, Failure> {
    std::env::var(name)
        .map_err(|_| Failure::new(format!("{name} is not set; run through `make loadtest`")))
}

/// A name no other run uses: `prefix`, the process and the clock.
fn unique(prefix: &str, separator: char) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!(
        "{prefix}{separator}{}{separator}{nanos}",
        std::process::id()
    )
}

/// A database created for one scenario.
pub struct Database {
    server: String,
    name: String,
}

impl Database {
    /// Creates an empty database named `loadtest_<process>_<time>` on the server
    /// `CODEHUB_TEST_POSTGRES_URL` names.
    ///
    /// # Errors
    ///
    /// Fails where the variable is not set or the server cannot create the database.
    pub async fn create() -> Result<Self, Failure> {
        let server = env("CODEHUB_TEST_POSTGRES_URL")?;
        let name = unique("loadtest", '_');
        let mut admin = PgConnection::connect(&server).await?;
        admin
            .execute(AssertSqlSafe(format!("create database {name}")))
            .await?;
        Ok(Self { server, name })
    }

    /// The URL of the database: the server's with the database replaced, and with the server's
    /// address replaced by `through`, a `host:port`, where one is given.
    ///
    /// # Errors
    ///
    /// Fails where the server's URL or `through` cannot be read as one.
    pub fn url(&self, through: Option<&str>) -> Result<String, Failure> {
        let unreadable = || Failure::new("CODEHUB_TEST_POSTGRES_URL is not a URL with a host");
        let mut url: Url = self.server.parse().map_err(|_| unreadable())?;
        url.set_path(&self.name);
        if let Some(address) = through {
            let (host, port) = address
                .rsplit_once(':')
                .and_then(|(host, port)| Some((host, port.parse().ok()?)))
                .ok_or_else(|| Failure::new(format!("{address} is not a host and a port")))?;
            url.set_host(Some(host)).map_err(|_| unreadable())?;
            url.set_port(Some(port)).map_err(|()| unreadable())?;
        }
        Ok(url.into())
    }

    /// The server's `host:port`.
    ///
    /// # Errors
    ///
    /// Fails where the server's URL names no host and port.
    pub fn address(&self) -> Result<String, Failure> {
        let url: Url = self
            .server
            .parse()
            .map_err(|_| Failure::new("CODEHUB_TEST_POSTGRES_URL is not a URL"))?;
        match (url.host_str(), url.port()) {
            (Some(host), Some(port)) => Ok(format!("{host}:{port}")),
            _ => Err(Failure::new(
                "CODEHUB_TEST_POSTGRES_URL names no host and port",
            )),
        }
    }

    /// Drops the database, closing the connections still open to it.
    ///
    /// # Errors
    ///
    /// Fails where the server cannot drop it.
    pub async fn remove(self) -> Result<(), Failure> {
        let mut admin = PgConnection::connect(&self.server).await?;
        admin
            .execute(AssertSqlSafe(format!(
                "drop database if exists {} with (force)",
                self.name
            )))
            .await?;
        Ok(())
    }
}

/// A bucket created for one scenario, on the S3 service of the check environment.
pub struct Bucket {
    http: reqwest::Client,
    bucket: rusty_s3::Bucket,
    credentials: Credentials,
}

impl Bucket {
    /// Creates a bucket named `loadtest-<process>-<time>`.
    ///
    /// # Errors
    ///
    /// Fails where a variable is not set or the service refuses.
    pub async fn create() -> Result<Self, Failure> {
        let endpoint: Url = env("CODEHUB_TEST_S3_ENDPOINT")?
            .parse()
            .map_err(|_| Failure::new("CODEHUB_TEST_S3_ENDPOINT is not a URL"))?;
        let bucket = rusty_s3::Bucket::new(
            endpoint,
            UrlStyle::Path,
            unique("loadtest", '-'),
            env("CODEHUB_TEST_S3_REGION")?,
        )
        .map_err(|error| Failure::new(format!("the S3 endpoint is not usable: {error}")))?;
        let credentials = Credentials::new(
            env("CODEHUB_TEST_S3_ACCESS_KEY")?,
            env("CODEHUB_TEST_S3_SECRET_KEY")?,
        );
        let this = Self {
            http: crate::api::client(),
            bucket,
            credentials,
        };
        let url = this.bucket.create_bucket(&this.credentials).sign(BOUND);
        let answer = this.http.put(url).send().await?;
        if !answer.status().is_success() {
            return Err(Failure::new(format!(
                "the S3 service refused to create the bucket: {}",
                answer.status()
            )));
        }
        Ok(this)
    }

    /// The bucket's name.
    fn name(&self) -> &str {
        self.bucket.name()
    }

    /// Deletes the bucket with what it holds, by the force-delete header MinIO named,
    /// `x-minio-force-delete`, which RustFS reads as well (rustfs/rustfs#9612).
    ///
    /// # Errors
    ///
    /// Fails where the service refuses.
    pub async fn remove(self) -> Result<(), Failure> {
        let mut action = self.bucket.delete_bucket(&self.credentials);
        action.headers_mut().insert("x-minio-force-delete", "true");
        let url = action.sign(BOUND);
        let answer = self
            .http
            .delete(url)
            .header("x-minio-force-delete", "true")
            .send()
            .await?;
        if !answer.status().is_success() {
            return Err(Failure::new(format!(
                "the S3 service refused to delete the bucket {}: {}",
                self.name(),
                answer.status()
            )));
        }
        Ok(())
    }
}

/// A started `codehub` process, killed when dropped.
pub struct Replica {
    child: Child,
    /// The URL the replica answers on.
    pub base: String,
}

impl Replica {
    /// Starts `binary`, the built `codehub`, on `127.0.0.1:0` against the database at
    /// `database_url` and `bucket`,
    /// with `settings` set after the check environment's, and waits for the line that names its
    /// address. What it prints after that, and its log, go to `sink`; without one they are read
    /// and dropped.
    ///
    /// # Errors
    ///
    /// Fails where a variable is not set, the process cannot start or its first line is not the
    /// one that names the address.
    pub async fn start(
        binary: &Path,
        database_url: &str,
        bucket: &Bucket,
        settings: &[(&str, String)],
        sink: Option<Sink>,
    ) -> Result<Self, Failure> {
        let mut child = Command::new(binary)
            .env("CODEHUB_LISTEN", "127.0.0.1:0")
            .env("CODEHUB_POSTGRES_URL", database_url)
            .env("CODEHUB_S3_ENDPOINT", env("CODEHUB_TEST_S3_ENDPOINT")?)
            .env("CODEHUB_S3_REGION", env("CODEHUB_TEST_S3_REGION")?)
            .env("CODEHUB_S3_BUCKET", bucket.name())
            .env("CODEHUB_S3_ACCESS_KEY", env("CODEHUB_TEST_S3_ACCESS_KEY")?)
            .env("CODEHUB_S3_SECRET_KEY", env("CODEHUB_TEST_S3_SECRET_KEY")?)
            .env("CODEHUB_OIDC_ISSUER", env("CODEHUB_TEST_OIDC_ISSUER")?)
            // One principal per scenario exceeds the default rate limits, of requests and of the
            // acceptances of uploads; the run measures the server (ADR 0055).
            .env("CODEHUB_RATE_LIMIT_PER_SECOND", "5000")
            .env("CODEHUB_RATE_LIMIT_BURST", "10000")
            .env("CODEHUB_ACCEPT_RATE_PER_SECOND", "5000")
            .env("CODEHUB_ACCEPT_RATE_BURST", "10000")
            .envs(settings.iter().map(|(name, value)| (*name, value)))
            .stdin(Stdio::null())
            .env("CODEHUB_LOG_FORMAT", "json")
            .env("CODEHUB_LOG", "info")
            .stdout(if sink.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let pipe = child
            .stderr
            .take()
            .ok_or_else(|| Failure::new("codehub has no stderr"))?;
        // The log is on standard output, read from the start so the child never blocks on it.
        if let Some(log) = child.stdout.take() {
            logs::drain(log, sink.clone());
        }
        let mut lines = BufReader::new(pipe).lines();
        let line = tokio::time::timeout(BOUND, lines.next_line())
            .await
            .map_err(|_| Failure::new("codehub printed no line within the bound"))??
            .unwrap_or_default();
        let Some(address) = line.strip_prefix("codehub listening on ") else {
            return Err(Failure::new(format!("codehub did not start: {line}")));
        };
        // The pipe is read to its end so the child never blocks writing to it.
        logs::drain(lines.into_inner(), sink);
        Ok(Self {
            child,
            base: format!("http://{address}"),
        })
    }

    /// How the process exited, where it is no longer running.
    ///
    /// # Errors
    ///
    /// Fails where the process cannot be inspected.
    pub fn exited(&mut self) -> Result<Option<ExitStatus>, Failure> {
        Ok(self.child.try_wait()?)
    }

    /// Kills the process and waits for it.
    pub async fn stop(mut self) {
        let _ = self.child.kill().await;
    }
}

/// An access token for `user` (`alice`, `bob`) from the password grant of the client `client`
/// (`TEST`) of the realm `CODEHUB_TEST_KEYCLOAK_ISSUER`, as `CODEHUB_TEST_KEYCLOAK_<client>_*`
/// name its variables.
///
/// # Errors
///
/// Fails where a variable is not set or Keycloak does not answer with an access token.
pub async fn token(client: &str, user: &str) -> Result<String, Failure> {
    let issuer = env("CODEHUB_TEST_KEYCLOAK_ISSUER")?;
    let password = env(&format!(
        "CODEHUB_TEST_KEYCLOAK_PASSWORD_{}",
        user.to_uppercase()
    ))?;
    let answer: serde_json::Value = crate::api::client()
        .post(format!("{issuer}/protocol/openid-connect/token"))
        .basic_auth(
            env(&format!("CODEHUB_TEST_KEYCLOAK_{client}_CLIENT_ID"))?,
            Some(env(&format!(
                "CODEHUB_TEST_KEYCLOAK_{client}_CLIENT_SECRET"
            ))?),
        )
        .form(&[
            ("grant_type", "password"),
            ("username", user),
            ("password", &password),
        ])
        .send()
        .await?
        .json()
        .await?;
    answer
        .get("access_token")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| Failure::new(format!("Keycloak gave {user} no access token: {answer}")))
}

/// An access token for `user` from the token endpoint `url`, by the password grant.
///
/// # Errors
///
/// Fails where the endpoint does not answer with an access token.
pub async fn password_token(
    url: &str,
    client_id: &str,
    client_secret: &str,
    user: &str,
    password: &str,
    scope: &str,
) -> Result<String, Failure> {
    let answer: serde_json::Value = crate::api::client()
        .post(url)
        .basic_auth(client_id, Some(client_secret))
        .form(&[
            ("grant_type", "password"),
            ("username", user),
            ("password", password),
            ("scope", scope),
        ])
        .send()
        .await?
        .json()
        .await?;
    answer
        .get("access_token")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| Failure::new(format!("{url} gave {user} no access token: {answer}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_database_and_reaches_it_through_another_address_where_asked() {
        let database = Database {
            server: "postgres://codehub:codehub@127.0.0.1:15432/postgres".to_owned(),
            name: "loadtest_1_2".to_owned(),
        };
        assert_eq!(database.address().unwrap(), "127.0.0.1:15432");
        assert_eq!(
            database.url(None).unwrap(),
            "postgres://codehub:codehub@127.0.0.1:15432/loadtest_1_2"
        );
        assert_eq!(
            database.url(Some("127.0.0.1:40001")).unwrap(),
            "postgres://codehub:codehub@127.0.0.1:40001/loadtest_1_2"
        );
        // The control: an address with no port is refused, not taken as the host alone.
        assert!(database.url(Some("127.0.0.1")).is_err());
    }
}
