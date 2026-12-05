//! The agent's side of the job API: describe, upload, report, each made again where it failed in
//! a way another attempt may not.

use std::collections::HashSet;
use std::time::Duration;

use reqwest::{Method, Response};
use serde::Serialize;

use crate::executor::{End, Execution, ExecutorError};
use crate::http_source::{
    UPLOAD_TIMEOUT, WireChange, WireGrant, WireObjects, WireProduced, WireStream, WireUpload,
    WireUploadGrants, WireUploads, address, objects_of,
};
use crate::job_source::{Address, Job, JobId, Produced, SourceError};
use crate::run_job::{Retry, description};

/// How long one call of the job API may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// The job API of one job, called with its token.
pub(super) struct JobApi {
    http: reqwest::Client,
    base: String,
    token: String,
    retry: Retry,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum WireEnd {
    Exited { code: i32 },
    Signalled { signal: u8 },
    NotStarted,
}

#[derive(Serialize)]
struct WireCheckReport<'a> {
    end: WireEnd,
    output_tail: &'a str,
    outputs: Vec<WireProduced>,
    caches: Vec<WireProduced>,
}

#[derive(Serialize)]
struct WireRunReport {
    end: WireEnd,
    stdout: Option<WireStream>,
    stderr: Option<WireStream>,
    objects: WireObjects,
    outputs: Vec<WireProduced>,
    caches: Vec<WireProduced>,
    changes: Vec<WireChange>,
    refused: Vec<String>,
}

/// Whether another attempt may succeed where this one failed.
fn transient(error: &SourceError) -> bool {
    match error {
        SourceError::Transport(_) | SourceError::Status(408 | 429 | 500..=599) => true,
        SourceError::Status(_)
        | SourceError::Token(_)
        | SourceError::NotHeld
        | SourceError::Malformed(_) => false,
    }
}

async fn send(request: reqwest::RequestBuilder) -> Result<Response, SourceError> {
    let response = request
        .send()
        .await
        .map_err(|error| SourceError::Transport(error.without_url().to_string()))?;
    let status = response.status();
    if status.is_success() {
        Ok(response)
    } else {
        Err(SourceError::Status(status.as_u16()))
    }
}

impl JobApi {
    pub(super) fn new(
        http: reqwest::Client,
        server: &str,
        job: JobId,
        token: String,
        retry: Retry,
    ) -> Self {
        let server = server.trim_end_matches('/');
        Self {
            http,
            base: format!("{server}/v1/runner/job/{job}"),
            token,
            retry,
        }
    }

    /// One call under `path`, answered with a success.
    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&impl Serialize>,
    ) -> Result<Response, SourceError> {
        let url = format!("{}{path}", self.base);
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
                send(request)
            })
            .await
    }

    pub(super) async fn describe(&self) -> Result<Job, SourceError> {
        let body = self
            .call(Method::GET, "", None::<&()>)
            .await?
            .bytes()
            .await
            .map_err(|error| SourceError::Transport(error.without_url().to_string()))?;
        description::parse(&body)
    }

    async fn put(&self, grant: &WireGrant, bytes: &[u8]) -> Result<(), SourceError> {
        self.retry
            .call(transient, || {
                let mut put = self
                    .http
                    .put(&grant.url)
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
    async fn upload(&self, objects: &[(Address, &[u8])]) -> Result<(), SourceError> {
        let mut seen = HashSet::new();
        let objects: Vec<&(Address, &[u8])> = objects
            .iter()
            .filter(|(address, _)| seen.insert(address.to_string()))
            .collect();
        if objects.is_empty() {
            return Ok(());
        }
        let request = WireUploads {
            files: objects
                .iter()
                .map(|(address, bytes)| WireUpload {
                    address: address.to_string(),
                    size: bytes.len(),
                })
                .collect(),
        };
        let granted: WireUploadGrants = self
            .call(Method::POST, "/uploads", Some(&request))
            .await?
            .json()
            .await
            .map_err(|error| SourceError::Malformed(error.to_string()))?;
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
    pub(super) async fn report(
        &self,
        job: &Job,
        result: Result<Execution, ExecutorError>,
    ) -> Result<(), SourceError> {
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
        let outputs = WireProduced::of(&produced.outputs);
        let caches = WireProduced::of(&produced.caches);
        if job.run.is_none() {
            let body = WireCheckReport {
                end,
                output_tail: &output,
                outputs,
                caches,
            };
            self.call(Method::POST, "/result", Some(&body)).await?;
        } else {
            let run = run.unwrap_or_default();
            let body = WireRunReport {
                end,
                stdout: WireStream::of(run.stdout.as_ref()),
                stderr: WireStream::of(run.stderr.as_ref()),
                objects: WireObjects::of(objects),
                outputs,
                caches,
                changes: run.changes.iter().map(WireChange::of).collect(),
                refused: run.refused,
            };
            self.call(Method::POST, "/result", Some(&body)).await?;
        }
        Ok(())
    }
}
