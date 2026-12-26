//! The refs of a repository as a list, and the release refs among them: created, moved and deleted
//! under the `release` action (ADR 0074). The proposal refs are listed here too, and changed in
//! [`crate::proposals`].

use std::sync::Arc;

use app::domain::ledger::release::{ReleaseName, ReleaseRef};
use app::port::driving::workspaces::source_control::{Refs, ReleaseChange};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::ApiState;
use crate::extract::{Authenticated, Body, Params, Queried, find, parse};
use crate::problem::Problem;

/// One ref, by its full name.
#[derive(Serialize)]
pub struct ListedRefBody {
    name: String,
    changeset: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    folder: Option<String>,
}

impl From<ReleaseRef> for ListedRefBody {
    fn from(release: ReleaseRef) -> Self {
        Self {
            name: format!("release/{}", release.name),
            changeset: release.target.to_string(),
            folder: release.folder.map(|folder| folder.to_string()),
        }
    }
}

#[derive(Serialize)]
pub struct RefsBody {
    refs: Vec<ListedRefBody>,
}

impl From<Refs> for RefsBody {
    fn from(refs: Refs) -> Self {
        let moved_by_the_server = [("main", refs.main), ("last-green", refs.last_green)]
            .into_iter()
            .filter_map(|(name, target)| {
                target.map(|target| ListedRefBody {
                    name: name.to_owned(),
                    changeset: target.to_string(),
                    folder: None,
                })
            });
        let folders = refs
            .folders
            .into_iter()
            .map(|(folder, target)| ListedRefBody {
                name: format!("last-green/{folder}"),
                changeset: target.to_string(),
                folder: None,
            });
        let proposals = refs
            .proposals
            .into_iter()
            .map(|(proposal, target)| ListedRefBody {
                name: format!("proposal/{proposal}"),
                changeset: target.to_string(),
                folder: None,
            });
        Self {
            refs: moved_by_the_server
                .chain(folders)
                .chain(refs.releases.into_iter().map(ListedRefBody::from))
                .chain(proposals)
                .collect(),
        }
    }
}

/// With `expected` the ref is moved from there; without it the ref is created, and only then may
/// `folder` be named.
#[derive(Deserialize)]
pub struct PutReleaseBody {
    target: String,
    expected: Option<String>,
    folder: Option<String>,
}

impl PutReleaseBody {
    fn change(self) -> Result<ReleaseChange, Problem> {
        let target = parse("changeset id", &self.target)?;
        match (self.expected, self.folder) {
            (None, folder) => Ok(ReleaseChange::Create {
                target,
                folder: folder.map(|folder| parse("folder", &folder)).transpose()?,
            }),
            (Some(expected), None) => Ok(ReleaseChange::Move {
                expected: parse("changeset id", &expected)?,
                target,
            }),
            (Some(_), Some(_)) => Err(Problem::bad_request(
                "a release ref keeps the folder it was created with; name none when moving it",
            )),
        }
    }
}

#[derive(Deserialize)]
pub struct ExpectedQuery {
    pub(crate) expected: String,
}

pub async fn list(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
) -> Result<Json<RefsBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let refs = ports.source_control.refs(&caller, repository).await?;
    Ok(Json(refs.into()))
}

pub async fn put(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, name)): Params<(String, String, String)>,
    Body(body): Body<PutReleaseBody>,
) -> Result<Json<ListedRefBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let name: ReleaseName = parse("release name", &name)?;
    let release = ports
        .source_control
        .put_release_ref(&caller, repository, &name, body.change()?)
        .await?;
    Ok(Json(release.into()))
}

pub async fn delete(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, name)): Params<(String, String, String)>,
    Queried(query): Queried<ExpectedQuery>,
) -> Result<StatusCode, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let name: ReleaseName = parse("release name", &name)?;
    ports
        .source_control
        .delete_release_ref(
            &caller,
            repository,
            &name,
            parse("changeset id", &query.expected)?,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
