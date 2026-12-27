//! The proposal refs of a repository: each points at a changeset made of its proposer's draft,
//! and is created, moved and deleted under the `propose` action (ADR 0105).

use std::sync::Arc;

use app::domain::ledger::proposal::ProposalName;
use app::port::driving::workspaces::source_control::{Landing, ProposalSummary};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::ApiState;
use crate::changesets::ActorBody;
use crate::extract::{Authenticated, Body, Params, Queried, find, parse};
use crate::problem::Problem;
use crate::releases::ExpectedQuery;
use crate::source_control::now;

/// With `expected` the ref is moved from there; without it the ref is created.
#[derive(Deserialize)]
pub struct PutProposalBody {
    draft: String,
    expected: Option<String>,
    message: Option<String>,
}

/// The ref as it then is.
#[derive(Serialize)]
pub struct ProposalBody {
    name: String,
    changeset: String,
}

/// The proposals a page holds, at most and where the request names no `limit`.
const PAGE_LIMIT: usize = 20;

#[derive(Deserialize)]
pub struct ListQuery {
    cursor: Option<String>,
    limit: Option<usize>,
}

/// A proposal; who made it, when and why are `null` where the caller may read none of the paths
/// it changes.
#[derive(Serialize)]
pub struct ListedProposalBody {
    name: String,
    changeset: String,
    author: Option<String>,
    actor: Option<ActorBody>,
    timestamp: Option<i64>,
    message: Option<String>,
    files: usize,
    added: Option<u64>,
    removed: Option<u64>,
    conflicts: Option<Vec<String>>,
}

impl From<ProposalSummary> for ListedProposalBody {
    fn from(proposal: ProposalSummary) -> Self {
        let (author, actor, timestamp, message) = match proposal.about {
            Some(about) => (
                Some(about.author),
                about.actor.map(ActorBody::new),
                Some(about.timestamp),
                Some(about.message),
            ),
            None => (None, None, None, None),
        };
        Self {
            name: proposal.name.to_string(),
            changeset: proposal.changeset.to_string(),
            author,
            actor,
            timestamp,
            message,
            files: proposal.files,
            added: proposal.lines.map(|lines| lines.added),
            removed: proposal.lines.map(|lines| lines.removed),
            conflicts: proposal
                .conflicts
                .map(|paths| paths.iter().map(ToString::to_string).collect()),
        }
    }
}

#[derive(Serialize)]
pub struct ProposalsBody {
    proposals: Vec<ListedProposalBody>,
    next: Option<String>,
}

/// `GET /v1/orgs/{org}/repos/{repo}/proposals`.
pub async fn list(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
    Queried(query): Queried<ListQuery>,
) -> Result<Json<ProposalsBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let limit = query.limit.unwrap_or(PAGE_LIMIT);
    if !(1..=PAGE_LIMIT).contains(&limit) {
        return Err(Problem::bad_request(format!(
            "limit is from 1 to {PAGE_LIMIT}"
        )));
    }
    let after = query
        .cursor
        .map(|cursor| parse::<ProposalName>("cursor", &cursor))
        .transpose()?;
    let page = ports
        .source_control
        .proposals(&caller, repository, after.as_ref(), limit)
        .await?;
    Ok(Json(ProposalsBody {
        proposals: page.proposals.into_iter().map(Into::into).collect(),
        next: page.next.map(|next| next.to_string()),
    }))
}

pub async fn put(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, name)): Params<(String, String, String)>,
    Body(body): Body<PutProposalBody>,
) -> Result<Json<ProposalBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let name: ProposalName = parse("proposal name", &name)?;
    let expected = body
        .expected
        .map(|expected| parse("changeset id", &expected))
        .transpose()?;
    let landing = Landing {
        message: body.message.unwrap_or_default(),
        timestamp: now(),
    };
    let changeset = ports
        .source_control
        .put_proposal_ref(
            &caller,
            repository,
            &name,
            &parse("draft name", &body.draft)?,
            expected,
            landing,
        )
        .await?;
    Ok(Json(ProposalBody {
        name: format!("proposal/{name}"),
        changeset: changeset.to_string(),
    }))
}

pub async fn delete(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, name)): Params<(String, String, String)>,
    Queried(query): Queried<ExpectedQuery>,
) -> Result<StatusCode, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let name: ProposalName = parse("proposal name", &name)?;
    ports
        .source_control
        .delete_proposal_ref(
            &caller,
            repository,
            &name,
            parse("changeset id", &query.expected)?,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
