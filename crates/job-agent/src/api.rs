//! The agent's side of the job API under `/v1/job/`: describe, upload, report, each made again
//! where it failed in a way another attempt may not.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;
use std::time::Duration;

use api_spec::job::{
    AgentCheckReport, AgentRunReport, ChangeKind, End as WireEnd, JobAcceptance,
    JobFileRegistration, JobIdentityToken, JobSecrets, JobUploads, ObjectCounts as WireObjects,
    ProducedFile as WireProduced, RegisteredFile, RegisteredState, RunChange, RunStream,
    TransferGrant, Upload, UploadAcceptance, UploadGrants, accept_path, describe_path, file_path,
    files_path, identity_token_path, result_path, secrets_path, uploads_path,
};
use chunking::ChunkList;
use reqwest::{Method, Response};
use serde::Serialize;

use crate::Retry;
use crate::description::{self, address};
use crate::executor::{End, Execution, ExecutorError};
use crate::job::{
    Address, Change, Job, JobId, Produced, ProducedFile, RunOutcome, Secrets, Stream,
};

/// How long one call of the job API may take, other than an acceptance or a report.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// How long one acceptance or one report may take. Each reads the store for every object it names,
/// so it is given longer than the server's own request limit (60 seconds by default), which then
/// answers first and has the call made again.
const ENDING_TIMEOUT: Duration = Duration::from_secs(120);

/// How many times an acceptance or a report is made where it fails in a way another attempt may
/// not, however long each took: one attempt alone may outlast the retry window.
const ENDING_TRIES: u32 = 5;

/// How long one upload to the object store may take.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// How many objects one batch of uploads names at most: one request for grants, their uploads and
/// one acceptance, which the server reads within its request limit.
const BATCH_LIMIT: usize = 200;

/// How many bytes the objects of one batch hold at most; an object larger is a batch of its own.
const BATCH_BYTES: u64 = 32 << 20;

/// How many times a large file is registered, its missing chunks uploaded between, before the
/// agent gives up.
const REGISTER_TRIES: u32 = 4;

/// How long the server holds each read of a registration that is pending, in seconds: within
/// [`ENDING_TIMEOUT`].
const REGISTERED_WAIT: u64 = 30;

/// How many times a pending registration is read before the agent gives up: half an hour.
const REGISTERED_READS: u32 = 60;

/// How a call of the job API is made again where it failed in a way another attempt may not.
#[derive(Clone, Copy)]
enum Call {
    /// Within the retry window, each attempt taking at most [`CALL_TIMEOUT`].
    Brief,
    /// An acceptance or a report: up to [`ENDING_TRIES`] times, each attempt taking at most
    /// [`ENDING_TIMEOUT`].
    Ending,
}

/// Why a call of the job API failed.
#[derive(Debug)]
pub(crate) enum ApiError {
    /// The server could not be reached, or the connection failed.
    Transport(String),
    /// The server answered with this status.
    Status(u16),
    /// The answer is not what the job API describes.
    Malformed(String),
    /// The server did not accept the upload of the object at this address.
    Unaccepted(String),
    /// The server refused, or did not name, the large file at this path, for this reason.
    Unnamed(String, String),
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(reason) => write!(f, "the call failed: {reason}"),
            Self::Status(status) => write!(f, "the server answered {status}"),
            Self::Malformed(reason) => write!(f, "the answer is malformed: {reason}"),
            Self::Unaccepted(address) => {
                write!(f, "the server did not accept the upload of {address}")
            }
            Self::Unnamed(path, reason) => {
                write!(f, "the server did not name the large file {path}: {reason}")
            }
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

    /// One call of `path`, answered with a success, made again as `call` says.
    async fn call(
        &self,
        method: Method,
        path: &str,
        call: Call,
        body: Option<&impl Serialize>,
    ) -> Result<Response, ApiError> {
        self.call_keeping(method, path, call, body, None).await
    }

    /// [`Self::call`], answering a response of status `kept` as one that succeeded.
    async fn call_keeping(
        &self,
        method: Method,
        path: &str,
        call: Call,
        body: Option<&impl Serialize>,
        kept: Option<u16>,
    ) -> Result<Response, ApiError> {
        let url = format!("{}{path}", self.server);
        let timeout = match call {
            Call::Brief => CALL_TIMEOUT,
            Call::Ending => ENDING_TIMEOUT,
        };
        let attempt = || {
            let mut request = self
                .http
                .request(method.clone(), &url)
                .bearer_auth(&self.token)
                .timeout(timeout);
            if let Some(body) = body {
                request = request.json(body);
            }
            send_keeping(request, kept)
        };
        match call {
            Call::Brief => self.retry.call(transient, attempt).await,
            Call::Ending => self.retry.tries(ENDING_TRIES, transient, attempt).await,
        }
    }

    pub(crate) async fn describe(&self) -> Result<Job, ApiError> {
        let body = self
            .call(
                Method::GET,
                &describe_path(self.job.value()),
                Call::Brief,
                None::<&()>,
            )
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
            .call(
                Method::GET,
                &secrets_path(self.job.value()),
                Call::Brief,
                None::<&()>,
            )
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
                Call::Brief,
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

    /// Uploads the objects among `objects` that the job neither holds nor was sent, each once, and
    /// has the server accept them (ADR 0113), one batch at a time ([`batches`]).
    async fn upload(&self, objects: &[Object<'_>]) -> Result<(), ApiError> {
        for batch in batches(objects) {
            self.upload_batch(&batch).await?;
        }
        Ok(())
    }

    /// Asks for grants for `batch`, uploads what is granted and has the server accept it.
    async fn upload_batch(&self, batch: &[&Object<'_>]) -> Result<(), ApiError> {
        let request = JobUploads {
            files: batch
                .iter()
                .map(|(address, bytes)| Upload {
                    address: address.to_string(),
                    size: bytes.len() as u64,
                })
                .collect(),
        };
        let granted: UploadGrants = self
            .call(
                Method::POST,
                &uploads_path(self.job.value()),
                Call::Brief,
                Some(&request),
            )
            .await?
            .json()
            .await
            .map_err(|error| ApiError::Malformed(error.to_string()))?;
        let mut uploads = Vec::new();
        for grant in granted.grants {
            let wanted = address(&grant.address)?;
            let Some((_, bytes)) = batch.iter().find(|(address, _)| *address == wanted) else {
                continue;
            };
            self.put(&grant.grant, bytes).await?;
            uploads.push((grant.upload, grant.address));
        }
        self.accept(uploads).await
    }

    /// Registers `file`, a run's change above 8 MiB, uploading and having the server accept the
    /// chunks it answers missing, and waits until the server names it (ADR 0113 "Large files", ADR 0126).
    ///
    /// # Errors
    ///
    /// [`ApiError::Unnamed`] where the server refuses the file or does not name it in time.
    async fn register(&self, file: &ProducedFile, list: &ChunkList) -> Result<(), ApiError> {
        let registration = JobFileRegistration {
            size: list.size(),
            chunks: list
                .chunks()
                .iter()
                .map(|chunk| Upload {
                    address: Address::new(chunk.digest).to_string(),
                    size: u64::from(chunk.length),
                })
                .collect(),
        };
        let chunks = file.objects();
        let unnamed = |reason: String| ApiError::Unnamed(file.path.to_string(), reason);
        for _ in 0..REGISTER_TRIES {
            let mut answer: RegisteredFile = self
                .call(
                    Method::POST,
                    &files_path(self.job.value()),
                    Call::Ending,
                    Some(&registration),
                )
                .await?
                .json()
                .await
                .map_err(|error| ApiError::Malformed(error.to_string()))?;
            let mut reads = 0;
            while answer.state == RegisteredState::Pending && reads < REGISTERED_READS {
                answer = self
                    .call(
                        Method::GET,
                        &file_path(self.job.value(), &answer.id, REGISTERED_WAIT),
                        Call::Ending,
                        None::<&()>,
                    )
                    .await?
                    .json()
                    .await
                    .map_err(|error| ApiError::Malformed(error.to_string()))?;
                reads += 1;
            }
            match answer.state {
                RegisteredState::Accepted => return Ok(()),
                RegisteredState::Refused => {
                    return Err(unnamed(answer.reason.unwrap_or_default()));
                }
                RegisteredState::Pending => break,
                RegisteredState::Missing => {
                    let missing: Vec<&Object<'_>> = answer
                        .missing
                        .iter()
                        .map(|wanted| {
                            let wanted = address(wanted)?;
                            chunks
                                .iter()
                                .find(|(address, _)| *address == wanted)
                                .ok_or_else(|| unnamed(format!("{wanted} is no chunk of it")))
                        })
                        .collect::<Result<_, ApiError>>()?;
                    // Each batch is accepted as soon as it is uploaded, so that a change whose
                    // chunks take longer to upload than a grant stands is resumed from what was
                    // held (ADR 0126).
                    for batch in batches_of(missing) {
                        self.upload_batch(&batch).await?;
                    }
                }
            }
        }
        Err(unnamed("it is not named yet".to_owned()))
    }

    /// Has the server accept `uploads`, each an upload's id with its object's address.
    ///
    /// # Errors
    ///
    /// [`ApiError::Unaccepted`] naming the first object whose upload the server did not accept.
    async fn accept(&self, uploads: Vec<(String, String)>) -> Result<(), ApiError> {
        if uploads.is_empty() {
            return Ok(());
        }
        let request = JobAcceptance {
            uploads: uploads.iter().map(|(upload, _)| upload.clone()).collect(),
        };
        let accepted: UploadAcceptance = self
            .call(
                Method::POST,
                &accept_path(self.job.value()),
                Call::Ending,
                Some(&request),
            )
            .await?
            .json()
            .await
            .map_err(|error| ApiError::Malformed(error.to_string()))?;
        let accepted: HashSet<String> = accepted.accepted.into_iter().collect();
        match uploads
            .into_iter()
            .find(|(upload, _)| !accepted.contains(upload))
        {
            Some((_, address)) => Err(ApiError::Unaccepted(address)),
            None => Ok(()),
        }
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
        for (file, list) in large_changes(run.as_ref()) {
            self.register(file, list).await?;
        }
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
            self.call(Method::POST, &path, Call::Ending, Some(&body))
                .await?;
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
            self.call(Method::POST, &path, Call::Ending, Some(&body))
                .await?;
        }
        Ok(())
    }
}

/// An object a report names, with its bytes.
type Object<'a> = (Address, Cow<'a, [u8]>);

/// `objects` once each by address, in batches of at most [`BATCH_LIMIT`] objects and
/// [`BATCH_BYTES`]; an object larger than that is a batch of its own.
fn batches<'o, 'a>(objects: &'o [Object<'a>]) -> Vec<Vec<&'o Object<'a>>> {
    batches_of(objects.iter().collect())
}

/// [`batches`] of the objects `objects` refers to.
fn batches_of<'o, 'a>(objects: Vec<&'o Object<'a>>) -> Vec<Vec<&'o Object<'a>>> {
    let mut seen = HashSet::new();
    let mut batches: Vec<Vec<&Object<'a>>> = Vec::new();
    let mut bytes = 0_u64;
    for object in objects {
        if !seen.insert(object.0.to_string()) {
            continue;
        }
        let size = object.1.len() as u64;
        match batches.last_mut() {
            Some(batch)
                if batch.len() < BATCH_LIMIT && bytes.saturating_add(size) <= BATCH_BYTES =>
            {
                bytes = bytes.saturating_add(size);
                batch.push(object);
            }
            Some(_) | None => {
                bytes = size;
                batches.push(vec![object]);
            }
        }
    }
    batches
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

/// A run's changes above 8 MiB, each with its chunks: source, which the server names before the
/// report may record it (ADR 0113 "Large files").
fn large_changes(run: Option<&RunOutcome>) -> Vec<(&ProducedFile, &ChunkList)> {
    run.iter()
        .flat_map(|run| &run.changes)
        .filter_map(|change| match change {
            Change::Written(file) => file.list.as_ref().map(|list| (file, list)),
            Change::Deleted(_) => None,
        })
        .collect()
}

/// Every object a report names that an acceptance takes, with its bytes: a chunked output's or
/// cache file's chunks and their list, and a run's changes of at most 8 MiB.
fn objects_of<'a>(produced: &'a Produced, run: Option<&'a RunOutcome>) -> Vec<Object<'a>> {
    let changed = run
        .iter()
        .flat_map(|run| &run.changes)
        .filter_map(|change| match change {
            Change::Written(file) if !file.chunked() => Some(file),
            Change::Written(_) | Change::Deleted(_) => None,
        });
    let mut objects: Vec<Object<'a>> = produced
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
