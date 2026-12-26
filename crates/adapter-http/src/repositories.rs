//! Organisations and repositories: creating, finding, deleting and undeleting them.

use std::sync::Arc;

use app::domain::organisation::timestamp::rfc3339;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::ApiState;
use crate::extract::{Authenticated, Body, Params, parse};
use crate::problem::Problem;
use crate::source_control::now;

#[derive(Deserialize)]
pub struct NewName {
    name: String,
}

#[derive(Serialize)]
pub struct Created {
    name: String,
}

/// A repository: its name and its identity, which a decision point may name it by and a job
/// identity token's `sub` carries (ADR 0122).
#[derive(Serialize)]
pub struct Repository {
    name: String,
    id: u64,
}

/// What a deletion answers.
#[derive(Serialize)]
pub struct Deleted {
    /// When the purge is due, RFC 3339 in UTC.
    purge_at: String,
}

impl Deleted {
    fn due(purge_at: i64) -> Json<Self> {
        Json(Self {
            purge_at: rfc3339(purge_at),
        })
    }
}

pub async fn create_organisation(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Body(new): Body<NewName>,
) -> Result<(StatusCode, Json<Created>), Problem> {
    let name = parse("organisation name", &new.name)?;
    ports
        .repositories
        .create_organisation(&caller, &name)
        .await?;
    Ok((StatusCode::CREATED, Json(Created { name: new.name })))
}

pub async fn create_repository(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params(organisation): Params<String>,
    Body(new): Body<NewName>,
) -> Result<(StatusCode, Json<Repository>), Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let name = parse("repository name", &new.name)?;
    let id = ports
        .repositories
        .create_repository(&caller, &organisation, &name)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(Repository {
            name: new.name,
            id: id.value(),
        }),
    ))
}

/// Answers a repository the caller may read; one it may not read is answered 404, as a missing one is.
pub async fn repository(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
) -> Result<Json<Repository>, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let name = parse("repository name", &repository)?;
    let id = ports
        .repositories
        .find_repository(&caller, &organisation, &name)
        .await?;
    Ok(Json(Repository {
        name: repository,
        id: id.value(),
    }))
}

pub async fn delete_organisation(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params(organisation): Params<String>,
) -> Result<Json<Deleted>, Problem> {
    let name = parse("organisation name", &organisation)?;
    let purge_at = ports
        .repositories
        .delete_organisation(&caller, &name, now())
        .await?;
    Ok(Deleted::due(purge_at))
}

pub async fn undelete_organisation(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params(organisation): Params<String>,
) -> Result<Json<Created>, Problem> {
    let name = parse("organisation name", &organisation)?;
    ports
        .repositories
        .undelete_organisation(&caller, &name)
        .await?;
    Ok(Json(Created { name: organisation }))
}

pub async fn delete_repository(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
) -> Result<Json<Deleted>, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let name = parse("repository name", &repository)?;
    let purge_at = ports
        .repositories
        .delete_repository(&caller, &organisation, &name, now())
        .await?;
    Ok(Deleted::due(purge_at))
}

pub async fn undelete_repository(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
) -> Result<Json<Repository>, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let name = parse("repository name", &repository)?;
    let id = ports
        .repositories
        .undelete_repository(&caller, &organisation, &name)
        .await?;
    Ok(Json(Repository {
        name: repository,
        id: id.value(),
    }))
}
