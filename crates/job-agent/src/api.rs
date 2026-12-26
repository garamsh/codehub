//! The agent's side of the job API under `/v1/job/`: describe, upload, report, each made again
//! where it failed in a way another attempt may not.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;
use std::time::Duration;

use api_spec::job::{
    AgentCheckReport, AgentRunReport, ChangeKind, End as WireEnd, JobIdentityToken, JobSecrets,
    JobUploadGrants, JobUploads, ObjectCounts as WireObjects, ProducedFile as WireProduced,
    RunChange, RunStream, TransferGrant, Upload, describe_path, identity_token_path, result_path,
    secrets_path, uploads_path,
};
use reqwest::{Method, Response};
use serde::Serialize;

use crate::Retry;
use crate::description::{self, address};
use crate::executor::{End, Execution, ExecutorError};
use crate::job::{
    Address, Change, Job, JobId, Produced, ProducedFile, RunOutcome, Secrets, Stream,
};

/// How long one call of the job API may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// How long one upload to the object store may take.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// Why a call of the job API failed.
#[derive(Debug)]
pub(crate) enum ApiError {
    /// The server could not be reached, or the connection failed.
    Transport(String),
    /// The server answered with this status.
    Status(u16),
    /// The answer is not what the job API describes.
    Malformed(String),
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(reason) => write!(f, "the call failed: {reason}"),
            Self::Status(status) => write!(f, "the server answered {status}"),
            Self::Malformed(reason) => write!(f, "the answer is malformed: {reason}"),
        }
    }
}

impl std::error::Error for ApiError {}

/// Whether another attempt may succeed where this one failed.
fn transient(error: &ApiError) -> bool {
    matches!(
        error,
        ApiError::Transport(_) | ApiError::Status(408 | 429 | 500..=599)
    )
}

async fn send(request: reqwest::RequestBuilder) -> Result<Response, ApiError> {
    send_keeping(request, None).await
}

/// Sends `request`, answering a response of status `kept` as one that succeeded, so that its
/// body can be read.
async fn send_keeping(
    request: reqwest::RequestBuilder,
    kept: Option<u16>,
) -> Result<Response, ApiError> {
    let response = request
        .send()
        .await
        .map_err(|error| ApiError::Transport(error.without_url().to_string()))?;
    let status = response.status();
    if status.is_success() || kept == Some(status.as_u16()) {
        Ok(response)
    } else {
        Err(ApiError::Status(status.as_u16()))
    }
}

/// What the job API answers when asked for a check's job's identity token.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum IdentityAnswer {
    /// The token.
    Token(String),
    /// None, since the installation issues none (404).
    Absent,
    /// None, since the server gives this job none (403), with the reason it gave.
    Refused(String),
}

/// The longest reason of a refused identity token the agent repeats.
const REASON_LIMIT: usize = 512;

/// The `detail` of a refusal's problem body, on one line and at most [`REASON_LIMIT`] bytes, or a
/// reason of its own where the body names none.
fn refusal_reason(body: &[u8]) -> String {
    let detail = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|problem| problem.get("detail")?.as_str().map(str::to_owned))
        .unwrap_or_else(|| "the server answered 403 and named no reason".to_owned());
    let mut line: String = detail
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if line.len() > REASON_LIMIT {
        let mut end = REASON_LIMIT;
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        line.truncate(end);
    }
    line
}

/// The job API of one job, called with its token.
pub(crate) struct JobApi {
    http: reqwest::Client,
    server: String,
    job: JobId,
    token: String,
    retry: Retry,
}

impl JobApi {
    pub(crate) fn new(
        http: reqwest::Client,
        server: &str,
        job: JobId,
        token: String,
        retry: Retry,
    ) -> Self {
        Self {
            http,
            server: server.trim_end_matches('/').to_owned(),
            job,
            token,
            retry,
        }
    }

    /// One call of `path`, answered with a success.
    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&impl Serialize>,
    ) -> Result<Response, ApiError> {
        self.call_keeping(method, path, body, None).await
    }

    /// [`Self::call`], answering a response of status `kept` as one that succeeded.
    async fn call_keeping(
        &self,
        method: Method,
        path: &str,
        body: Option<&impl Serialize>,
        kept: Option<u16>,
    ) -> Result<Response, ApiError> {
        let url = format!("{}{path}", self.server);
        self.retry
            .call(transient, || {
                let mut request = self
                    .http
                    .request(method.clone(), &url)
                    .bearer_auth(&self.token)
                    .timeout(CALL_TIMEOUT);
                if let Some(body) = body {
                    request = request.json(body);
                }
                send_keeping(request, kept)
            })
            .await
    }

    pub(crate) async fn describe(&self) -> Result<Job, ApiError> {
        let body = self
            .call(Method::GET, &describe_path(self.job.value()), None::<&()>)
            .await?
            .bytes()
            .await
            .map_err(|error| ApiError::Transport(error.without_url().to_string()))?;
        description::parse(&body)
    }

    /// The secrets of a trusted job's repository (ADR 0095). A server older than the route answers
    /// 404 and keeps no secret, so that is none.
    pub(crate) async fn secrets(&self) -> Result<Secrets, ApiError> {
        let answer = self
            .call(Method::GET, &secrets_path(self.job.value()), None::<&()>)
            .await;
        let response = match answer {
            Err(ApiError::Status(404)) => return Ok(Secrets::default()),
            answer => answer?,
        };
        // The body holds the values, so a parse error is not named.
        let secrets: JobSecrets = response
            .json()
            .await
            .map_err(|_| ApiError::Malformed("the secrets are not a JobSecrets".to_owned()))?;
        Ok(Secrets::new(
            secrets
                .secrets
                .into_iter()
                .map(|secret| (secret.name, secret.value))
                .collect(),
        ))
    }

    /// A check's job's identity token (ADR 0122). An installation that issues none answers 404,
    /// and a job it gives none, such as a check in a folder whose name is not UTF-8, 403 with the
    /// reason as its problem's `detail`.
    pub(crate) async fn identity_token(&self) -> Result<IdentityAnswer, ApiError> {
        let answer = self
            .call_keeping(
                Method::GET,
                &identity_token_path(self.job.value()),
                None::<&()>,
                Some(403),
            )
            .await;
        let response = match answer {
            Err(ApiError::Status(404)) => return Ok(IdentityAnswer::Absent),
            answer => answer?,
        };
        if response.status().as_u16() == 403 {
            let body = response
                .bytes()
                .await
                .map_err(|error| ApiError::Transport(error.without_url().to_string()))?;
            return Ok(IdentityAnswer::Refused(refusal_reason(&body)));
        }
        // The body holds the token, so a parse error is not named.
        let issued: JobIdentityToken = response.json().await.map_err(|_| {
            ApiError::Malformed("the identity token is not a JobIdentityToken".to_owned())
        })?;
        Ok(IdentityAnswer::Token(issued.token))
    }

    async fn put(&self, grant: &TransferGrant, bytes: &[u8]) -> Result<(), ApiError> {
        let method = Method::from_bytes(grant.method.as_bytes())
            .map_err(|_| ApiError::Malformed(format!("{:?} is no method", grant.method)))?;
        self.retry
            .call(transient, || {
                let mut put = self
                    .http
                    .request(method.clone(), &grant.url)
                    .timeout(UPLOAD_TIMEOUT)
                    .body(bytes.to_vec());
                for header in &grant.headers {
                    put = put.header(&header.name, &header.value);
                }
                send(put)
            })
            .await
            .map(|_| ())
    }

    /// Uploads the objects among `objects` that the object store lacks, each once.
    async fn upload(&self, objects: &[(Address, Cow<'_, [u8]>)]) -> Result<(), ApiError> {
        let mut seen = HashSet::new();
        let objects: Vec<&(Address, Cow<'_, [u8]>)> = objects
            .iter()
            .filter(|(address, _)| seen.insert(address.to_string()))
            .collect();
        if objects.is_empty() {
            return Ok(());
        }
        let request = JobUploads {
            files: objects
                .iter()
                .map(|(address, bytes)| Upload {
                    address: address.to_string(),
                    size: bytes.len() as u64,
                })
                .collect(),
        };
        let granted: JobUploadGrants = self
            .call(
                Method::POST,
                &uploads_path(self.job.value()),
                Some(&request),
            )
            .await?
            .json()
            .await
            .map_err(|error| ApiError::Malformed(error.to_string()))?;
        for grant in granted.grants {
            let wanted = address(&grant.address)?;
            if let Some((_, bytes)) = objects.iter().find(|(address, _)| *address == wanted) {
                self.put(&grant.grant, bytes).await?;
            }
        }
        Ok(())
    }

    /// Uploads what the report of `job` names, then reports. A report names only objects the
    /// store holds, so a failed upload sends none, and the runner reports an executor error.
    pub(crate) async fn report(
        &self,
        job: &Job,
        result: Result<Execution, ExecutorError>,
    ) -> Result<(), ApiError> {
        let (end, output, produced, objects, run) = match result {
            Ok(execution) => {
                let end = match execution.end {
                    End::Exited(code) => WireEnd::Exited { code },
                    End::Signalled(signal) => WireEnd::Signalled { signal },
                    End::Stopped(_) => WireEnd::NotStarted,
                };
                (
                    end,
                    execution.output,
                    execution.produced,
                    execution.objects,
                    execution.run,
                )
            }
            Err(error) => (
                WireEnd::NotStarted,
                error.to_string(),
                Produced::default(),
                None,
                None,
            ),
        };
        self.upload(&objects_of(&produced, run.as_ref())).await?;
        let outputs = produced_of(&produced.outputs);
        let caches = produced_of(&produced.caches);
        let path = result_path(self.job.value());
        if job.run.is_none() {
            let body = AgentCheckReport {
                end,
                output_tail: output,
                outputs,
                caches,
            };
            self.call(Method::POST, &path, Some(&body)).await?;
        } else {
            let run = run.unwrap_or_default();
            let counts = objects.unwrap_or_default();
            let body = AgentRunReport {
                end,
                stdout: run.stdout.as_ref().map(stream_of),
                stderr: run.stderr.as_ref().map(stream_of),
                objects: WireObjects {
                    downloaded: counts.downloaded as u64,
                    from_cache: counts.cached as u64,
                },
                outputs,
                caches,
                changes: run.changes.iter().map(change_of).collect(),
                refused: run.refused,
            };
            self.call(Method::POST, &path, Some(&body)).await?;
        }
        Ok(())
    }
}

fn produced_of(files: &[ProducedFile]) -> Vec<WireProduced> {
    files
        .iter()
        .map(|file| WireProduced {
            path: file.path.to_string(),
            address: file.address.to_string(),
            executable: file.executable,
            chunked: file.chunked(),
        })
        .collect()
}

fn stream_of(stream: &Stream) -> RunStream {
    RunStream {
        address: stream.address.to_string(),
        cut: stream.cut,
    }
}

fn change_of(change: &Change) -> RunChange {
    match change {
        Change::Written(file) => RunChange {
            path: file.path.to_string(),
            kind: if file.executable {
                ChangeKind::Executable
            } else {
                ChangeKind::Regular
            },
            address: Some(file.address.to_string()),
            chunked: file.chunked(),
        },
        Change::Deleted(path) => RunChange {
            path: path.to_string(),
            kind: ChangeKind::Deleted,
            address: None,
            chunked: false,
        },
    }
}

/// Every object a report names, with its bytes: a chunked file's chunks and their list.
fn objects_of<'a>(
    produced: &'a Produced,
    run: Option<&'a RunOutcome>,
) -> Vec<(Address, Cow<'a, [u8]>)> {
    let changed = run
        .iter()
        .flat_map(|run| &run.changes)
        .filter_map(|change| match change {
            Change::Written(file) => Some(file),
            Change::Deleted(_) => None,
        });
    let mut objects: Vec<(Address, Cow<'a, [u8]>)> = produced
        .outputs
        .iter()
        .chain(&produced.caches)
        .chain(changed)
        .flat_map(ProducedFile::objects)
        .collect();
    for stream in run
        .iter()
        .flat_map(|run| run.stdout.iter().chain(&run.stderr))
    {
        objects.push((stream.address, Cow::Borrowed(stream.bytes.as_slice())));
    }
    objects
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusals_reason_is_its_problems_detail_on_one_line() {
        let body = br#"{"title":"Forbidden","detail":"job 7's check is in a folder\nwhose name is not UTF-8"}"#;

        assert_eq!(
            refusal_reason(body),
            "job 7's check is in a folder whose name is not UTF-8"
        );
    }

    #[test]
    fn a_refusal_naming_no_reason_is_given_one_and_a_long_reason_is_cut() {
        assert_eq!(
            refusal_reason(b""),
            "the server answered 403 and named no reason"
        );
        let long =
            serde_json::to_vec(&serde_json::json!({"detail": "é".repeat(REASON_LIMIT)})).unwrap();
        let reason = refusal_reason(&long);
        assert!(reason.len() <= REASON_LIMIT, "{}", reason.len());
        assert!(reason.len() > REASON_LIMIT - 2, "{}", reason.len());
    }
}
