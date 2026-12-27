//! Organisations and repositories: creating, describing, finding, listing, deleting and
//! undeleting them.

use std::str::FromStr;
use std::sync::Arc;

use app::domain::organisation::description::Description;
use app::domain::organisation::listing::{Limit, Page, PageRequest};
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::organisation::timestamp::rfc3339;
use app::port::driving::organisation::repositories::RepositoryOverview;
use app::port::driving::workspaces::repository_list::ListedRepository;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

use crate::ApiState;
use crate::extract::{Authenticated, Body, Params, Queried, parse};
use crate::problem::Problem;
use crate::source_control::now;

#[derive(Deserialize)]
pub struct NewName {
    name: String,
}

/// A repository to create: its name, and its description, empty where it is not given.
#[derive(Deserialize)]
pub struct NewRepository {
    name: String,
    #[serde(default)]
    description: String,
}

/// A repository's new description.
#[derive(Deserialize)]
pub struct NewDescription {
    description: String,
}

/// Which page of a listing to answer: the one after `cursor`, which the page before gave as its
/// `next`, or the first; and how many entries it holds, 50 where `limit` is not given.
#[derive(Deserialize)]
pub struct PageQuery {
    cursor: Option<String>,
    limit: Option<u64>,
}

impl PageQuery {
    /// The page asked for, of entries named by `N`.
    pub(crate) fn request<N: FromStr>(&self) -> Result<PageRequest<N>, Problem> {
        let limit = match self.limit {
            Some(limit) => {
                Limit::new(limit).map_err(|error| Problem::bad_request(error.to_string()))?
            }
            None => Limit::default(),
        };
        let after = self.cursor.as_deref().map(cursor_name).transpose()?;
        Ok(PageRequest { after, limit })
    }
}

/// The name a cursor holds. A cursor is opaque to its caller; it is the name of the last entry
/// of the page before, in unpadded base64url.
fn cursor_name<N: FromStr>(cursor: &str) -> Result<N, Problem> {
    let refused = || Problem::bad_request("not a cursor this listing gave");
    let bytes = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| refused())?;
    let text = String::from_utf8(bytes).map_err(|_| refused())?;
    text.parse().map_err(|_| refused())
}

/// The cursor of the page after the entry named `name`.
pub(crate) fn cursor(name: &impl ToString) -> String {
    URL_SAFE_NO_PAD.encode(name.to_string())
}

/// A page of organisations.
#[derive(Serialize)]
pub struct OrganisationsBody {
    orgs: Vec<OrganisationBody>,
    next: Option<String>,
}

/// An organisation, as a listing shows it.
#[derive(Serialize)]
pub struct OrganisationBody {
    name: String,
}

impl From<Page<OrganisationName, OrganisationName>> for OrganisationsBody {
    fn from(page: Page<OrganisationName, OrganisationName>) -> Self {
        Self {
            orgs: page
                .entries
                .into_iter()
                .map(|name| OrganisationBody {
                    name: name.to_string(),
                })
                .collect(),
            next: page.next.as_ref().map(cursor),
        }
    }
}

/// A repository as the screens show it: its name, its identity, its description and whether
/// every principal may read it, `null` where an outside decision point decides.
#[derive(Serialize)]
pub struct OverviewBody {
    name: String,
    id: u64,
    description: String,
    public: Option<bool>,
}

impl From<RepositoryOverview> for OverviewBody {
    fn from(overview: RepositoryOverview) -> Self {
        Self {
            name: overview.name.to_string(),
            id: overview.id.value(),
            description: overview.description.to_string(),
            public: overview.public,
        }
    }
}

/// A listed repository: what [`OverviewBody`] holds, and the changeset its `main` points at,
/// `null` before anything has landed.
#[derive(Serialize)]
pub struct ListedBody {
    #[serde(flatten)]
    overview: OverviewBody,
    main: Option<String>,
}

/// A page of repositories.
#[derive(Serialize)]
pub struct RepositoriesBody {
    repos: Vec<ListedBody>,
    next: Option<String>,
}

impl From<Page<ListedRepository, RepositoryName>> for RepositoriesBody {
    fn from(page: Page<ListedRepository, RepositoryName>) -> Self {
        Self {
            repos: page
                .entries
                .into_iter()
                .map(|listed| ListedBody {
                    overview: listed.repository.into(),
                    main: listed.main.map(|main| main.to_string()),
                })
                .collect(),
            next: page.next.as_ref().map(cursor),
        }
    }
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

/// Answers the organisations the caller sees, a page at a time.
pub async fn organisations(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Queried(query): Queried<PageQuery>,
) -> Result<Json<OrganisationsBody>, Problem> {
    let page = ports
        .repositories
        .organisations(&caller, &query.request()?)
        .await?;
    Ok(Json(page.into()))
}

/// Answers the repositories of an organisation the caller may read, a page at a time.
pub async fn list_repositories(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params(organisation): Params<String>,
    Queried(query): Queried<PageQuery>,
) -> Result<Json<RepositoriesBody>, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let page = ports
        .repository_list
        .repositories(&caller, &organisation, &query.request()?)
        .await?;
    Ok(Json(page.into()))
}

pub async fn create_repository(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params(organisation): Params<String>,
    Body(new): Body<NewRepository>,
) -> Result<(StatusCode, Json<Repository>), Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let name = parse("repository name", &new.name)?;
    let description: Description = parse("description", &new.description)?;
    let id = ports
        .repositories
        .create_described_repository(&caller, &organisation, &name, &description)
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
) -> Result<Json<OverviewBody>, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let name = parse("repository name", &repository)?;
    let overview = ports
        .repositories
        .repository(&caller, &organisation, &name)
        .await?;
    Ok(Json(overview.into()))
}

/// Replaces a repository's description and answers the repository as it now stands.
pub async fn describe_repository(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
    Body(new): Body<NewDescription>,
) -> Result<Json<OverviewBody>, Problem> {
    let organisation = parse("organisation name", &organisation)?;
    let name = parse("repository name", &repository)?;
    let description = parse("description", &new.description)?;
    let overview = ports
        .repositories
        .describe_repository(&caller, &organisation, &name, &description)
        .await?;
    Ok(Json(overview.into()))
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
