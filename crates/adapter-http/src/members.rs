//! Members of an organisation, its teams, their grants, and which of its repositories are public.

use std::sync::Arc;

use app::domain::organisation::principal::Caller;
use app::port::driven::organisation::membership::{Access, Role};
use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;

use crate::ApiState;
use crate::extract::{Authenticated, Body, Params, PrincipalBody, Queried, parse, parse_prefix};
use crate::problem::Problem;

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoleBody {
    Admin,
    Member,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessBody {
    Read,
    Write,
    Run,
    ImagePull,
    ImagePush,
    Release,
    Propose,
    Secrets,
}

#[derive(Deserialize)]
pub struct MemberBody {
    #[serde(flatten)]
    principal: PrincipalBody,
    role: RoleBody,
}

#[derive(Deserialize)]
pub struct TeamGrantBody {
    prefix: String,
    access: AccessBody,
}

#[derive(Deserialize)]
pub struct GrantBody {
    #[serde(flatten)]
    principal: PrincipalBody,
    prefix: String,
    access: AccessBody,
}

pub async fn add_member(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params(organisation): Params<String>,
    Body(member): Body<MemberBody>,
) -> Result<StatusCode, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let role = match member.role {
        RoleBody::Admin => Role::Admin,
        RoleBody::Member => Role::Member,
    };
    ports
        .members
        .add_member(&caller, &organisation, member.principal.principal()?, role)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn remove_member(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params(organisation): Params<String>,
    Queried(member): Queried<PrincipalBody>,
) -> Result<StatusCode, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    ports
        .members
        .remove_member(&caller, &organisation, member.principal()?)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn add_grant(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
    Body(grant): Body<GrantBody>,
) -> Result<StatusCode, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let repository = parse("repository name", &repository)?;
    ports
        .members
        .add_grant(
            &caller,
            &organisation,
            grant.principal.principal()?,
            &repository,
            parse_prefix(&grant.prefix)?,
            access(&grant.access),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn remove_grant(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
    Queried(grant): Queried<GrantBody>,
) -> Result<StatusCode, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let repository = parse("repository name", &repository)?;
    ports
        .members
        .remove_grant(
            &caller,
            &organisation,
            grant.principal.principal()?,
            &repository,
            parse_prefix(&grant.prefix)?,
            access(&grant.access),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn create_team(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, team)): Params<(String, String)>,
) -> Result<StatusCode, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let team = parse("team name", &team)?;
    ports
        .members
        .create_team(&caller, &organisation, &team)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn delete_team(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, team)): Params<(String, String)>,
) -> Result<StatusCode, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let team = parse("team name", &team)?;
    ports
        .members
        .delete_team(&caller, &organisation, &team)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn add_team_member(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, team)): Params<(String, String)>,
    Body(member): Body<PrincipalBody>,
) -> Result<StatusCode, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let team = parse("team name", &team)?;
    ports
        .members
        .add_team_member(&caller, &organisation, &team, member.principal()?)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn remove_team_member(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, team)): Params<(String, String)>,
    Queried(member): Queried<PrincipalBody>,
) -> Result<StatusCode, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let team = parse("team name", &team)?;
    ports
        .members
        .remove_team_member(&caller, &organisation, &team, member.principal()?)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn add_team_grant(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, team)): Params<(String, String, String)>,
    Body(grant): Body<TeamGrantBody>,
) -> Result<StatusCode, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let repository = parse("repository name", &repository)?;
    let team = parse("team name", &team)?;
    ports
        .members
        .add_team_grant(
            &caller,
            &organisation,
            &team,
            &repository,
            parse_prefix(&grant.prefix)?,
            access(&grant.access),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn remove_team_grant(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, team)): Params<(String, String, String)>,
    Queried(grant): Queried<TeamGrantBody>,
) -> Result<StatusCode, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let repository = parse("repository name", &repository)?;
    let team = parse("team name", &team)?;
    ports
        .members
        .remove_team_grant(
            &caller,
            &organisation,
            &team,
            &repository,
            parse_prefix(&grant.prefix)?,
            access(&grant.access),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Makes the repository public where `public`, and private again otherwise.
async fn set_public(
    ports: &ApiState,
    caller: &Caller,
    organisation: &str,
    repository: &str,
    public: bool,
) -> Result<StatusCode, Problem> {
    let organisation = parse("organisation name", organisation)?;
    let repository = parse("repository name", repository)?;
    ports
        .members
        .set_public(caller, &organisation, &repository, public)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn make_public(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
) -> Result<StatusCode, Problem> {
    set_public(&ports, &caller, &organisation, &repository, true).await
}

pub async fn make_private(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
) -> Result<StatusCode, Problem> {
    set_public(&ports, &caller, &organisation, &repository, false).await
}

const fn access(body: &AccessBody) -> Access {
    match body {
        AccessBody::Read => Access::Read,
        AccessBody::Write => Access::Write,
        AccessBody::Run => Access::Run,
        AccessBody::ImagePull => Access::ImagePull,
        AccessBody::ImagePush => Access::ImagePush,
        AccessBody::Release => Access::Release,
        AccessBody::Propose => Access::Propose,
        AccessBody::Secrets => Access::Secrets,
    }
}
