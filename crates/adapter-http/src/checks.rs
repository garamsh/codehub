//! The checks of a repository: the jobs of a changeset, cancelling a job, the refs checks move, and
//! the plan of a draft.

use std::sync::Arc;

use app::domain::checks::job::{Job, JobId, JobState};
use app::domain::checks::revert::Revert;
use app::domain::ledger::proposal::ProposalName;
use app::domain::organisation::name::DraftName;
use app::domain::organisation::principal::Caller;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::port::driven::ledger::changeset_log::Ref;
use app::port::driving::checks::{ChangesetChecks, Plan, PlanOutcome, RunReason};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::ApiState;
use crate::extract::{Authenticated, Params, Queried, find, parse};
use crate::problem::Problem;
use crate::source_control::now;

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StateBody {
    Waiting,
    Queued,
    Running,
    Passed,
    Failed,
    TimedOut,
    Cancelled,
    Skipped,
    Cached,
}

#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RevertBody {
    Landed { changeset: String },
    Conflicted { paths: Vec<String> },
    Failed { reason: String },
}

impl From<Revert> for RevertBody {
    fn from(revert: Revert) -> Self {
        match revert {
            Revert::Landed(changeset) => Self::Landed {
                changeset: changeset.to_string(),
            },
            Revert::Conflicted(paths) => Self::Conflicted {
                paths: paths.iter().map(ToString::to_string).collect(),
            },
            Revert::Failed { reason } => Self::Failed { reason },
        }
    }
}

#[derive(Serialize)]
pub struct ListedBody {
    id: u64,
    name: String,
    blocking: bool,
    labels: Vec<String>,
    state: StateBody,
    exit_code: Option<i32>,
    output_tail: String,
    lease_expires_at: Option<i64>,
    deadline: Option<i64>,
    revert: Option<RevertBody>,
    queued_at: Option<i64>,
    started_at: Option<i64>,
    ended_at: Option<i64>,
}

#[derive(Serialize)]
pub struct ChecksBody {
    planned: bool,
    checks: Vec<ListedBody>,
}

#[derive(Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum ReasonBody {
    InputsChanged,
    #[serde(rename = "needs_run")]
    NeedRuns {
        check: String,
    },
    NoPassedRun,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanOutcomeBody {
    Run,
    Cached,
}

#[derive(Serialize)]
pub struct PlannedBody {
    name: String,
    blocking: bool,
    inputs: Vec<String>,
    outcome: Option<PlanOutcomeBody>,
    reasons: Vec<ReasonBody>,
}

#[derive(Serialize)]
pub struct PlanBody {
    checks: Vec<PlannedBody>,
}

impl From<Plan> for PlanBody {
    fn from(plan: Plan) -> Self {
        let checks = plan
            .checks
            .into_iter()
            .map(|planned| {
                let (outcome, reasons) = match planned.outcome {
                    PlanOutcome::Cached => (Some(PlanOutcomeBody::Cached), Vec::new()),
                    PlanOutcome::Withheld => (None, Vec::new()),
                    PlanOutcome::Run(reasons) => (
                        Some(PlanOutcomeBody::Run),
                        reasons
                            .into_iter()
                            .map(|reason| match reason {
                                RunReason::InputsChanged => ReasonBody::InputsChanged,
                                RunReason::NeedRuns(check) => ReasonBody::NeedRuns {
                                    check: check.to_string(),
                                },
                                RunReason::NoPassedRun => ReasonBody::NoPassedRun,
                            })
                            .collect(),
                    ),
                };
                PlannedBody {
                    name: planned.check.to_string(),
                    blocking: planned.blocking,
                    inputs: planned.inputs.iter().map(ToString::to_string).collect(),
                    outcome,
                    reasons,
                }
            })
            .collect();
        Self { checks }
    }
}

#[derive(Serialize)]
pub struct RefBody {
    name: String,
    changeset: String,
}

impl From<Job> for ListedBody {
    fn from(job: Job) -> Self {
        let (state, lease_expires_at, deadline) = match job.state {
            JobState::Waiting => (StateBody::Waiting, None, None),
            JobState::Queued => (StateBody::Queued, None, None),
            JobState::Running {
                lease_expires_at,
                deadline,
            } => (StateBody::Running, Some(lease_expires_at), Some(deadline)),
            JobState::Passed => (StateBody::Passed, None, None),
            JobState::Failed => (StateBody::Failed, None, None),
            JobState::TimedOut => (StateBody::TimedOut, None, None),
            JobState::Cancelled => (StateBody::Cancelled, None, None),
            JobState::Skipped => (StateBody::Skipped, None, None),
            JobState::Cached => (StateBody::Cached, None, None),
        };
        Self {
            id: job.id.value(),
            name: job.check.id().to_string(),
            blocking: job.check.blocking,
            labels: job.check.labels.iter().map(ToString::to_string).collect(),
            state,
            exit_code: job.exit_code,
            output_tail: String::from_utf8_lossy(&job.output).into_owned(),
            lease_expires_at,
            deadline,
            revert: job.revert.map(Into::into),
            queued_at: job.times.queued_at,
            started_at: job.times.started_at,
            ended_at: job.times.ended_at,
        }
    }
}

pub async fn list(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, changeset)): Params<(String, String, String)>,
) -> Result<Json<ChecksBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let changeset: Address = parse("address", &changeset)?;
    let ChangesetChecks { planned, jobs } = ports
        .checks
        .checks_of(&caller, repository, changeset, now())
        .await?;
    Ok(Json(ChecksBody {
        planned,
        checks: jobs.into_iter().map(Into::into).collect(),
    }))
}

pub async fn cancel(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, job)): Params<(String, String, u64)>,
) -> Result<StatusCode, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    ports
        .checks
        .cancel(&caller, repository, JobId::new(job))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn reference(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, name)): Params<(String, String, String)>,
) -> Result<Json<RefBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let reference = match name.as_str() {
        "main" => Ref::Main,
        "last-green" => Ref::LastGreen,
        _ => return Err(Problem::not_found("no such ref")),
    };
    read_ref(&ports, &caller, repository, name, reference).await
}

pub async fn folder_reference(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, folder)): Params<(String, String, String)>,
) -> Result<Json<RefBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let name = format!("last-green/{folder}");
    let reference = Ref::FolderLastGreen(parse("path", &folder)?);
    read_ref(&ports, &caller, repository, name, reference).await
}

/// The answer of reading `reference`, which is called `name`, for `caller`.
async fn read_ref(
    ports: &ApiState,
    caller: &Caller,
    repository: RepositoryId,
    name: String,
    reference: Ref,
) -> Result<Json<RefBody>, Problem> {
    let changeset = ports
        .checks
        .reference(caller, repository, reference)
        .await?;
    let changeset = changeset.ok_or_else(|| Problem::not_found("the ref is not set"))?;
    Ok(Json(RefBody {
        name,
        changeset: changeset.to_string(),
    }))
}

pub async fn plan(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, draft)): Params<(String, String, String)>,
) -> Result<Json<PlanBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let draft: DraftName = parse("draft name", &draft)?;
    let plan = ports.checks.plan(&caller, repository, &draft).await?;
    Ok(Json(plan.into()))
}

/// The proposal to plan, after `proposal/`. In the query, where the web role forwards a `/`.
#[derive(Deserialize)]
pub struct ProposalPlanQuery {
    name: String,
}

/// `GET /v1/orgs/{org}/repos/{repo}/proposals/plan?name=<name>`.
pub async fn proposal_plan(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
    Queried(query): Queried<ProposalPlanQuery>,
) -> Result<Json<PlanBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let name: ProposalName = parse("proposal name", &query.name)?;
    let plan = ports
        .checks
        .proposal_plan(&caller, repository, &name)
        .await?;
    Ok(Json(plan.into()))
}
