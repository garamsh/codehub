//! The job API under `/v1/job/` (ADR 0077, ADR 0090): what a job's own agent describes, uploads,
//! has accepted and reports its job with, to the job token its claim issued.

use std::collections::BTreeMap;
use std::sync::Arc;

use app::domain::checks::job::{End, Job, JobId, Produced};
use app::domain::checks::run::Run;
use app::domain::source::upload::RegisteredFileId;
use app::port::driving::checks::job_api::{AgentReport, Description};
use app::port::driving::checks::jobs::{ClaimedCache, ClaimedFile};
use axum::Json;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use crate::ApiState;
use crate::extract::{Body, JobBearer, Params, Queried, read_up_to};
use crate::jobs::{
    ChangeIn, JobFileBody, ObjectCountsBody, ProducedBody, RunCacheBody, StreamIn, UploadsBody,
    run_env, text,
};
use crate::overload::Accepter;
use crate::problem::Problem;
use crate::source_control::{
    AcceptedBody, FileRegistrationBody, FileWaitQuery, RegisteredFileBody, UploadGrantsBody, now,
    registration_place, upload_ids, waiting,
};

/// A job as its agent is told of it.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DescriptionBody {
    Check {
        id: u64,
        command: String,
        timeout: u64,
        env: BTreeMap<&'static str, String>,
        outputs: Vec<String>,
        caches: Vec<String>,
        files: Vec<JobFileBody>,
    },
    Run {
        id: u64,
        command: String,
        timeout: u64,
        env: BTreeMap<&'static str, String>,
        add: Vec<String>,
        outputs: Vec<String>,
        files: Vec<JobFileBody>,
        caches: Vec<RunCacheBody>,
    },
}

impl DescriptionBody {
    fn check(job: &Job, files: Vec<ClaimedFile>) -> Self {
        let mut env = BTreeMap::new();
        env.insert("CODEHUB_ORGANISATION", job.organisation.to_string());
        env.insert("CODEHUB_REPOSITORY", job.repository.to_string());
        env.insert("CODEHUB_CHANGESET", job.changeset.to_string());
        env.insert("CODEHUB_CHECK", job.check.id().to_string());
        env.insert("CODEHUB_FOLDER", text(&job.check.folder));
        Self::Check {
            id: job.id.value(),
            command: job.check.command.as_str().to_owned(),
            timeout: job.check.timeout.seconds(),
            env,
            outputs: job.output_prefixes().iter().map(text).collect(),
            caches: job.cache_prefixes().iter().map(text).collect(),
            files: files.into_iter().map(JobFileBody::from).collect(),
        }
    }

    fn run(run: &Run, files: Vec<ClaimedFile>, caches: Vec<ClaimedCache>) -> Self {
        let request = &run.request;
        Self::Run {
            id: run.id.value(),
            command: request.command.as_str().to_owned(),
            timeout: request.timeout.seconds(),
            env: run_env(request),
            add: request.add.iter().map(ToString::to_string).collect(),
            outputs: request.outputs.iter().map(ToString::to_string).collect(),
            files: files.into_iter().map(JobFileBody::from).collect(),
            caches: caches.into_iter().map(RunCacheBody::from).collect(),
        }
    }
}

/// How the command ended.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EndIn {
    Exited { code: i32 },
    Signalled { signal: u8 },
    NotStarted,
}

impl From<EndIn> for End {
    fn from(end: EndIn) -> Self {
        match end {
            EndIn::Exited { code } => Self::Exited(code),
            EndIn::Signalled { signal } => Self::Signalled(signal),
            EndIn::NotStarted => Self::NotStarted,
        }
    }
}

#[derive(Deserialize)]
pub struct CheckReportBody {
    end: EndIn,
    output_tail: String,
    #[serde(default)]
    outputs: Vec<ProducedBody>,
    #[serde(default)]
    caches: Vec<ProducedBody>,
}

#[derive(Deserialize)]
pub struct AgentRunReportBody {
    end: EndIn,
    stdout: Option<StreamIn>,
    stderr: Option<StreamIn>,
    objects: ObjectCountsBody,
    outputs: Vec<ProducedBody>,
    caches: Vec<ProducedBody>,
    changes: Vec<ChangeIn>,
    refused: Vec<String>,
}

/// An agent's report: a run's names its `changes`, a check's its `output_tail`.
#[derive(Deserialize)]
#[serde(untagged)]
pub enum AgentReportBody {
    Run(AgentRunReportBody),
    Check(CheckReportBody),
}

fn produced(outputs: Vec<ProducedBody>, caches: Vec<ProducedBody>) -> Result<Produced, Problem> {
    Ok(Produced {
        outputs: outputs
            .into_iter()
            .map(ProducedBody::file)
            .collect::<Result<_, _>>()?,
        caches: caches
            .into_iter()
            .map(ProducedBody::file)
            .collect::<Result<_, _>>()?,
    })
}

impl AgentReportBody {
    fn report(self) -> Result<AgentReport, Problem> {
        Ok(match self {
            Self::Check(body) => AgentReport::Check {
                end: body.end.into(),
                output: body.output_tail.into_bytes(),
                produced: produced(body.outputs, body.caches)?,
            },
            Self::Run(body) => AgentReport::Run {
                end: body.end.into(),
                stdout: body.stdout.map(StreamIn::stream).transpose()?,
                stderr: body.stderr.map(StreamIn::stream).transpose()?,
                objects: body.objects.counts(),
                produced: produced(body.outputs, body.caches)?,
                changes: body
                    .changes
                    .into_iter()
                    .map(ChangeIn::change)
                    .collect::<Result<_, _>>()?,
                refused: body.refused,
            },
        })
    }
}

pub async fn describe(
    State(ports): State<Arc<ApiState>>,
    JobBearer(token): JobBearer,
    Params(job): Params<u64>,
) -> Result<Json<DescriptionBody>, Problem> {
    let described = ports
        .job_api
        .describe(JobId::new(job), &token, now())
        .await?;
    Ok(Json(match described {
        Description::Check { job, files } => DescriptionBody::check(&job, files),
        Description::Run { run, files, caches } => DescriptionBody::run(&run, files, caches),
    }))
}

pub async fn uploads(
    State(ports): State<Arc<ApiState>>,
    JobBearer(token): JobBearer,
    Params(job): Params<u64>,
    Body(request): Body<UploadsBody>,
) -> Result<Json<UploadGrantsBody>, Problem> {
    let grants = ports
        .job_api
        .grant_uploads(JobId::new(job), &token, request.files()?, now())
        .await?;
    Ok(Json(grants.into()))
}

pub async fn accept_uploads(
    State(ports): State<Arc<ApiState>>,
    JobBearer(token): JobBearer,
    Params(job): Params<u64>,
    Body(request): Body<JobAcceptBody>,
) -> Result<Json<AcceptedBody>, Problem> {
    let uploads = upload_ids(&request.uploads)?;
    let job = JobId::new(job);
    let now = now();
    // Counted only for the job's own token, so that no other caller spends the job's bucket.
    ports.job_api.authorise(job, &token, now).await?;
    ports
        .limits
        .accepts
        .admit(&Accepter::Job(job))
        .map_err(Problem::rate_limited)?;
    let answers = ports
        .job_api
        .accept_uploads(job, &token, uploads, now)
        .await?;
    Ok(Json(answers.into()))
}

/// `POST /v1/job/{id}/uploads/files`: registers a file above 8 MiB for the job. The body is read
/// only for the job's own token, in a place of its own.
pub async fn register_file(
    State(ports): State<Arc<ApiState>>,
    JobBearer(token): JobBearer,
    Params(job): Params<u64>,
    request: Request,
) -> Result<Json<RegisteredFileBody>, Problem> {
    let job = JobId::new(job);
    let now = now();
    ports.job_api.authorise(job, &token, now).await?;
    let _place = registration_place(&ports)?;
    let bytes = read_up_to(request.into_body(), ports.limits.registration_bytes).await?;
    let body = FileRegistrationBody::read(&bytes)?;
    drop(bytes);
    let file = body.file()?;
    drop(body);
    let (id, registered) = ports.job_api.register_file(job, &token, file, now).await?;
    Ok(Json(RegisteredFileBody::new(id, registered)))
}

/// `GET /v1/job/{id}/uploads/files/{file}`: where a file the job registered stands, waiting up to
/// `wait` seconds while it is pending. Another's is 404, as one that never was.
pub async fn registered_file(
    State(ports): State<Arc<ApiState>>,
    JobBearer(token): JobBearer,
    Params((job, id)): Params<(u64, String)>,
    Queried(query): Queried<FileWaitQuery>,
) -> Result<Json<RegisteredFileBody>, Problem> {
    let job = JobId::new(job);
    let Ok(id) = id.parse::<RegisteredFileId>() else {
        ports.job_api.authorise(job, &token, now()).await?;
        return Err(Problem::not_found("no such registered file"));
    };
    waiting(&ports, id, query.wait(), || {
        ports.job_api.registered_file(job, &token, id, now())
    })
    .await
}

#[derive(Deserialize)]
pub struct JobAcceptBody {
    uploads: Vec<String>,
}

/// A check's job's identity token (ADR 0094).
#[derive(Serialize)]
pub struct IdentityTokenBody {
    token: String,
}

/// Answers a check's job its identity token, kept by no cache.
pub async fn identity_token(
    State(ports): State<Arc<ApiState>>,
    JobBearer(token): JobBearer,
    Params(job): Params<u64>,
) -> Result<Response, Problem> {
    let token = ports
        .job_api
        .identity_token(JobId::new(job), &token, now())
        .await?;
    let body = IdentityTokenBody { token };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
}

pub async fn report(
    State(ports): State<Arc<ApiState>>,
    JobBearer(token): JobBearer,
    Params(job): Params<u64>,
    Body(report): Body<AgentReportBody>,
) -> Result<StatusCode, Problem> {
    ports
        .job_api
        .report_job(JobId::new(job), &token, report.report()?, now())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
