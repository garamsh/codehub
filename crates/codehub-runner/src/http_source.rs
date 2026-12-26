//! The HTTP adapter of the job source port.

use std::time::Duration;

use async_trait::async_trait;
use reqwest::StatusCode;
use runner::driver::Isolation;
use runner::job_source::{
    Heartbeat, Job, JobId, JobKind, JobSource, Report, SourceError, Status, StopReason,
};
use serde::{Deserialize, Serialize};
use tracing::Instrument;

use crate::config::ExecutorKind;
use crate::token::TokenSource;

/// How long a claim may take. The server holds it, so this exceeds any hold.
const CLAIM_TIMEOUT: Duration = Duration::from_secs(300);

/// How long any other request may take. A heartbeat that waits longer than the server's lease
/// would let the job be handed to another runner while this one still runs it.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// A check's job, as far as the runner reads it.
#[derive(Deserialize)]
struct WireJob {
    id: u64,
    organisation: String,
    repository_id: u64,
    changeset: String,
    check: WireCheck,
    heartbeat_interval: u64,
    token: String,
}

#[derive(Deserialize)]
struct WireCheck {
    id: String,
    timeout: u64,
}

/// A run's job, as far as the runner reads it.
#[derive(Deserialize)]
struct WireRunJob {
    id: u64,
    organisation: String,
    repository_id: u64,
    draft: String,
    timeout: u64,
    heartbeat_interval: u64,
    token: String,
}

/// What a claim answers: a run when it names a draft, a check job otherwise.
#[derive(Deserialize)]
#[serde(untagged)]
enum WireClaim {
    Run(WireRunJob),
    Check(WireJob),
}

#[derive(Serialize)]
struct WireClaimRequest {
    executor: &'static str,
    isolation: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    instance: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum WireHeartbeat {
    Continue,
    Stop { reason: WireReason },
    Ended,
}

/// The body of the question which jobs are held.
#[derive(Serialize)]
struct WireHeldRequest {
    jobs: Vec<u64>,
}

/// Its answer.
#[derive(Deserialize)]
struct WireHeld {
    held: Vec<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireReason {
    Cancelled,
    TimedOut,
}

#[derive(Serialize)]
struct WireResult<'a> {
    status: &'static str,
    output_tail: &'a str,
    outputs: [(); 0],
    caches: [(); 0],
}

#[derive(Serialize)]
struct WireObjects {
    downloaded: u64,
    from_cache: u64,
}

#[derive(Serialize)]
struct WireRunReport {
    outcome: &'static str,
    exit_code: Option<i32>,
    stdout: Option<()>,
    stderr: Option<()>,
    objects: WireObjects,
    outputs: [(); 0],
    caches: [(); 0],
    changes: [(); 0],
    refused: [(); 0],
}

const fn status_name(status: Status) -> &'static str {
    match status {
        Status::Failed => "failed",
        Status::TimedOut => "timed_out",
        Status::Cancelled => "cancelled",
    }
}

/// How a run ended where its agent did not report it.
const fn outcome_name(status: Status) -> &'static str {
    match status {
        Status::Failed => "executor_failed",
        Status::TimedOut => "timed_out",
        Status::Cancelled => "cancelled",
    }
}

/// Talks to a codehub server's runner API.
pub struct HttpJobSource {
    http: reqwest::Client,
    server: String,
    tokens: TokenSource,
    call_timeout: Duration,
    executor: Option<(ExecutorKind, Isolation)>,
    instance: Option<String>,
}

impl HttpJobSource {
    /// A source for the server at `server`, authenticating with tokens from `tokens`.
    #[must_use]
    pub fn new(http: reqwest::Client, server: &str, tokens: TokenSource) -> Self {
        Self {
            http,
            server: server.trim_end_matches('/').to_owned(),
            tokens,
            call_timeout: CALL_TIMEOUT,
            executor: None,
            instance: None,
        }
    }

    /// The same source, claiming as a runner that runs jobs on `executor`, whose driver isolates
    /// them as `isolation` says. Without it a claim
    /// names none, and the server takes it as `host`.
    #[must_use]
    pub const fn with_executor(mut self, executor: ExecutorKind, isolation: Isolation) -> Self {
        self.executor = Some((executor, isolation));
        self
    }

    /// The same source, claiming as the instance `name`. It is sent only beside an executor.
    #[must_use]
    pub fn with_instance(mut self, name: String) -> Self {
        self.instance = Some(name);
        self
    }

    /// The same source, with `timeout` as the longest a heartbeat or a result report may take.
    #[must_use]
    pub const fn with_call_timeout(mut self, timeout: Duration) -> Self {
        self.call_timeout = timeout;
        self
    }

    async fn post(
        &self,
        path: &str,
        timeout: Duration,
        body: Option<&impl Serialize>,
    ) -> Result<reqwest::Response, SourceError> {
        let token = self
            .tokens
            .token()
            .await
            .map_err(|error| SourceError::Token(error.to_string()))?;
        let mut request = self
            .http
            .post(format!("{}{path}", self.server))
            .timeout(timeout);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        // The call's span, so that the server's span for it is its child.
        let span = tracing::info_span!(
            "call",
            otel.name = %crate::traceparent::route(path),
            otel.kind = "client",
        );
        if let Some(traceparent) =
            crate::traceparent::of_span(&span).or_else(|| crate::traceparent::for_path(path))
        {
            request = request.header("traceparent", traceparent);
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .instrument(span)
            .await
            .map_err(|error| SourceError::Transport(error.to_string()))?;
        match response.status() {
            StatusCode::NOT_FOUND => Err(SourceError::NotHeld),
            status if status.is_success() => Ok(response),
            status => Err(SourceError::Status(status.as_u16())),
        }
    }
}

#[async_trait]
impl JobSource for HttpJobSource {
    async fn claim(&self) -> Result<Option<Job>, SourceError> {
        let body = self.executor.map(|(executor, isolation)| WireClaimRequest {
            executor: match executor {
                ExecutorKind::Host => "host",
                ExecutorKind::Kubernetes => "kubernetes",
            },
            isolation: match isolation {
                Isolation::None => "none",
                Isolation::Container => "container",
                Isolation::Vm => "vm",
            },
            instance: self.instance.clone(),
        });
        let response = self
            .post("/v1/runner/jobs/claim", CLAIM_TIMEOUT, body.as_ref())
            .await?;
        if response.status() == StatusCode::NO_CONTENT {
            return Ok(None);
        }
        let wire: WireClaim = response
            .json()
            .await
            .map_err(|error| SourceError::Malformed(error.to_string()))?;
        Ok(Some(match wire {
            WireClaim::Run(run) => Job {
                id: JobId::new(run.id),
                token: run.token,
                heartbeat_interval: Duration::from_secs(run.heartbeat_interval),
                timeout: Duration::from_secs(run.timeout),
                organisation: run.organisation,
                repository: run.repository_id,
                kind: JobKind::Run { draft: run.draft },
            },
            WireClaim::Check(check) => Job {
                id: JobId::new(check.id),
                token: check.token,
                heartbeat_interval: Duration::from_secs(check.heartbeat_interval),
                timeout: Duration::from_secs(check.check.timeout),
                organisation: check.organisation,
                repository: check.repository_id,
                kind: JobKind::Check {
                    check: check.check.id,
                    changeset: check.changeset,
                },
            },
        }))
    }

    async fn heartbeat(&self, job: JobId) -> Result<Heartbeat, SourceError> {
        let response = self
            .post(
                &format!("/v1/runner/jobs/{job}/heartbeat"),
                self.call_timeout,
                None::<&()>,
            )
            .await?;
        let wire: WireHeartbeat = response
            .json()
            .await
            .map_err(|error| SourceError::Malformed(error.to_string()))?;
        Ok(match wire {
            WireHeartbeat::Continue => Heartbeat::Continue,
            WireHeartbeat::Stop {
                reason: WireReason::Cancelled,
            } => Heartbeat::Stop(StopReason::Cancelled),
            WireHeartbeat::Stop {
                reason: WireReason::TimedOut,
            } => Heartbeat::Stop(StopReason::TimedOut),
            WireHeartbeat::Ended => Heartbeat::Ended,
        })
    }

    async fn report(&self, job: &Job, report: &Report) -> Result<(), SourceError> {
        let path = format!("/v1/runner/jobs/{}/result", job.id);
        let sent = match job.kind {
            JobKind::Run { .. } => {
                let body = WireRunReport {
                    outcome: outcome_name(report.status),
                    exit_code: None,
                    stdout: None,
                    stderr: None,
                    objects: WireObjects {
                        downloaded: 0,
                        from_cache: 0,
                    },
                    outputs: [],
                    caches: [],
                    changes: [],
                    refused: [],
                };
                self.post(&path, self.call_timeout, Some(&body)).await
            }
            JobKind::Check { .. } => {
                let body = WireResult {
                    status: status_name(report.status),
                    output_tail: &report.output,
                    outputs: [],
                    caches: [],
                };
                self.post(&path, self.call_timeout, Some(&body)).await
            }
        };
        sent.map(|_| ())
    }

    async fn release(&self, job: JobId) -> Result<(), SourceError> {
        self.post(
            &format!("/v1/runner/jobs/{job}/release"),
            self.call_timeout,
            None::<&()>,
        )
        .await?;
        Ok(())
    }

    async fn held(&self, jobs: &[JobId]) -> Result<Vec<JobId>, SourceError> {
        let body = WireHeldRequest {
            jobs: jobs.iter().map(|job| job.value()).collect(),
        };
        let answer: WireHeld = self
            .post("/v1/runner/jobs/held", self.call_timeout, Some(&body))
            .await?
            .json()
            .await
            .map_err(|error| SourceError::Malformed(error.to_string()))?;
        Ok(answer.held.into_iter().map(JobId::new).collect())
    }
}

#[cfg(test)]
mod tests;
