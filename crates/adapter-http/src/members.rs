//! Members of an organisation, its teams, their grants, and which of its repositories are public.

use std::sync::Arc;

use app::domain::organisation::listing::Page;
use app::domain::organisation::principal::{Caller, Identity, PrincipalId};
use app::port::driven::organisation::membership::{Access, Role};
use app::port::driving::organisation::members::{ListedHolderKind, ListedMember, ListedTeam};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::ApiState;
use crate::extract::{Authenticated, Body, Params, PrincipalBody, Queried, parse, parse_prefix};
use crate::jobs::text;
use crate::problem::Problem;
use crate::repositories::{PageQuery, cursor};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RoleBody {
    Admin,
    Member,
}

#[derive(Deserialize, Serialize)]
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

/// An identity a principal is verified as.
#[derive(Serialize)]
pub struct IdentityBody {
    issuer: String,
    subject: String,
}

fn identity_bodies(identities: &[Identity]) -> Vec<IdentityBody> {
    identities
        .iter()
        .map(|identity| IdentityBody {
            issuer: identity.issuer().to_owned(),
            subject: identity.subject().to_owned(),
        })
        .collect()
}

#[derive(Serialize)]
pub struct ListedMemberBody {
    principal: String,
    role: RoleBody,
    identities: Vec<IdentityBody>,
}

#[derive(Serialize)]
pub struct MembersBody {
    members: Vec<ListedMemberBody>,
    next: Option<String>,
}

#[derive(Serialize)]
pub struct ListedTeamBody {
    name: String,
    members: u64,
}

#[derive(Serialize)]
pub struct TeamsBody {
    teams: Vec<ListedTeamBody>,
    next: Option<String>,
}

#[derive(Serialize)]
pub struct HeldGrantBody {
    prefix: String,
    access: AccessBody,
}

/// Exactly one of a principal, with its identities, and a team, with its size.
#[derive(Serialize)]
#[serde(untagged)]
pub enum HolderBody {
    Principal {
        principal: String,
        identities: Vec<IdentityBody>,
        grants: Vec<HeldGrantBody>,
    },
    Team {
        team: String,
        members: u64,
        grants: Vec<HeldGrantBody>,
    },
}

#[derive(Serialize)]
pub struct HoldersBody {
    holders: Vec<HolderBody>,
    next: Option<String>,
}

pub async fn list_members(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params(organisation): Params<String>,
    Queried(query): Queried<PageQuery>,
) -> Result<Json<MembersBody>, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let page = ports
        .members
        .members(&caller, &organisation, query.request()?)
        .await?;
    Ok(Json(members_body(page)))
}

pub async fn list_team_members(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, team)): Params<(String, String)>,
    Queried(query): Queried<PageQuery>,
) -> Result<Json<MembersBody>, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let team = parse("team name", &team)?;
    let page = ports
        .members
        .team_members(&caller, &organisation, &team, query.request()?)
        .await?;
    Ok(Json(members_body(page)))
}

fn members_body(page: Page<ListedMember, PrincipalId>) -> MembersBody {
    let members = page
        .entries
        .into_iter()
        .map(|member| ListedMemberBody {
            principal: member.principal.to_string(),
            role: match member.role {
                Role::Admin => RoleBody::Admin,
                Role::Member => RoleBody::Member,
            },
            identities: identity_bodies(&member.identities),
        })
        .collect();
    MembersBody {
        members,
        next: page.next.as_ref().map(cursor),
    }
}

pub async fn list_teams(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params(organisation): Params<String>,
    Queried(query): Queried<PageQuery>,
) -> Result<Json<TeamsBody>, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let page = ports
        .members
        .teams(&caller, &organisation, query.request()?)
        .await?;
    let teams = page
        .entries
        .into_iter()
        .map(|ListedTeam { name, members }| ListedTeamBody {
            name: name.to_string(),
            members,
        })
        .collect();
    Ok(Json(TeamsBody {
        teams,
        next: page.next.as_ref().map(cursor),
    }))
}

pub async fn list_grants(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
    Queried(query): Queried<PageQuery>,
) -> Result<Json<HoldersBody>, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let repository = parse("repository name", &repository)?;
    let page = ports
        .members
        .grants(&caller, &organisation, &repository, query.request()?)
        .await?;
    let holders = page
        .entries
        .into_iter()
        .map(|listed| {
            let grants = listed
                .grants
                .into_iter()
                .map(|(prefix, access)| HeldGrantBody {
                    prefix: text(&prefix),
                    access: access_body(access),
                })
                .collect();
            match listed.holder {
                ListedHolderKind::Principal {
                    principal,
                    identities,
                } => HolderBody::Principal {
                    principal: principal.to_string(),
                    identities: identity_bodies(&identities),
                    grants,
                },
                ListedHolderKind::Team(ListedTeam { name, members }) => HolderBody::Team {
                    team: name.to_string(),
                    members,
                    grants,
                },
            }
        })
        .collect();
    Ok(Json(HoldersBody {
        holders,
        next: page.next.as_ref().map(cursor),
    }))
}

const fn access_body(access: Access) -> AccessBody {
    match access {
        Access::Read => AccessBody::Read,
        Access::Write => AccessBody::Write,
        Access::Run => AccessBody::Run,
        Access::ImagePull => AccessBody::ImagePull,
        Access::ImagePush => AccessBody::ImagePush,
        Access::Release => AccessBody::Release,
        Access::Propose => AccessBody::Propose,
        Access::Secrets => AccessBody::Secrets,
    }
}
