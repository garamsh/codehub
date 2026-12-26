//! The proposal refs of a repository: each points at a changeset made of its proposer's draft,
//! and is created, moved and deleted under the `propose` action (ADR 0105).

use std::sync::Arc;

use app::domain::ledger::proposal::ProposalName;
use app::port::driving::workspaces::source_control::Landing;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::ApiState;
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
