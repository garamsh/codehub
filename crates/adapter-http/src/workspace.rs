//! The workspace: opening, reading, describing, snapshotting, restoring and diffing a draft, and
//! listing the files of a changeset (ADR 0048).

use std::collections::BTreeMap;
use std::sync::Arc;

use app::domain::ledger::changeset::Change;
use app::domain::organisation::name::DraftName;
use app::domain::store::address::Address;
use app::domain::store::file::File;
use app::domain::store::path::Path;
use app::domain::workspaces::diff::{ContentDiff, KindChange};
use app::domain::workspaces::draft::{ChangeStatus, Edit};
use app::port::driving::workspaces::source_control::{ListedFile, PathDiff, Workspace};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::ApiState;
use crate::extract::{Authenticated, Body, Params, Queried, find, parse, parse_prefix};
use crate::principal::ActorBody;
use crate::problem::Problem;
use crate::source_control::{
    ChunkBody, GrantBody, KindBody, PreconditionBody, chunk_bodies, preconditions,
};

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StatusBody {
    Added,
    Modified,
    Deleted,
}

impl From<ChangeStatus> for StatusBody {
    fn from(status: ChangeStatus) -> Self {
        match status {
            ChangeStatus::Added => Self::Added,
            ChangeStatus::Modified => Self::Modified,
            ChangeStatus::Deleted => Self::Deleted,
        }
    }
}

#[derive(Serialize)]
pub struct ChangedPathBody {
    path: String,
    status: StatusBody,
    kind: KindBody,
    chunked: bool,
    content: Option<String>,
    download: Option<GrantBody>,
    chunks: Vec<ChunkBody>,
}

#[derive(Serialize)]
pub struct WorkspaceBody {
    instance: u64,
    version: u64,
    base: Option<String>,
    description: String,
    recorded_at: i64,
    expires_at: Option<i64>,
    changes: Vec<ChangedPathBody>,
    #[serde(skip_serializing_if = "Option::is_none")]
    actor: Option<ActorBody>,
}

impl From<Workspace> for WorkspaceBody {
    fn from(workspace: Workspace) -> Self {
        Self {
            instance: workspace.instance.get(),
            version: workspace.version,
            base: workspace.base.map(|base| base.to_string()),
            description: workspace.description,
            recorded_at: workspace.recorded_at,
            expires_at: workspace.expires_at,
            changes: workspace
                .changes
                .into_iter()
                .map(|changed| ChangedPathBody {
                    path: changed.path.to_string(),
                    status: changed.status.into(),
                    kind: changed.kind.into(),
                    chunked: changed.chunked,
                    content: changed.content.map(|content| content.to_string()),
                    download: changed.download.map(GrantBody::from),
                    chunks: chunk_bodies(changed.chunks),
                })
                .collect(),
            actor: workspace.actor.as_ref().map(ActorBody::from),
        }
    }
}

#[derive(Deserialize)]
pub struct DiscardQuery {
    version: u64,
}

#[derive(Deserialize)]
pub struct DescriptionBody {
    description: String,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum ActionBody {
    File {
        kind: KindBody,
        #[serde(default)]
        chunked: bool,
        content: String,
    },
    Delete,
    Restore,
}

#[derive(Deserialize)]
pub struct SnapshotChangeBody {
    path: String,
    #[serde(flatten)]
    action: ActionBody,
}

#[derive(Deserialize)]
pub struct SnapshotBody {
    changes: Vec<SnapshotChangeBody>,
    /// What must hold for the snapshot to be applied (ADR 0103); absent for nothing.
    #[serde(default, rename = "if")]
    preconditions: Vec<PreconditionBody>,
}

#[derive(Deserialize)]
pub struct DiffQuery {
    path: Option<String>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ContentDiffBody {
    Lines { unified: String },
    Binary,
    Kind,
}

#[derive(Serialize)]
pub struct KindChangeBody {
    before: KindBody,
    after: KindBody,
}

impl From<KindChange> for KindChangeBody {
    fn from(change: KindChange) -> Self {
        Self {
            before: change.before.into(),
            after: change.after.into(),
        }
    }
}

#[derive(Serialize)]
pub struct PathDiffBody {
    path: String,
    status: StatusBody,
    diff: ContentDiffBody,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind_change: Option<KindChangeBody>,
}

#[derive(Serialize)]
pub struct DiffBody {
    diffs: Vec<PathDiffBody>,
}

impl From<PathDiff> for PathDiffBody {
    fn from(diff: PathDiff) -> Self {
        Self {
            path: diff.path.to_string(),
            status: diff.status.into(),
            diff: match diff.diff {
                ContentDiff::Lines(unified) => ContentDiffBody::Lines { unified },
                ContentDiff::Binary => ContentDiffBody::Binary,
                ContentDiff::KindOnly => ContentDiffBody::Kind,
            },
            kind_change: diff.kind_change.map(KindChangeBody::from),
        }
    }
}

#[derive(Deserialize)]
pub struct FilesQuery {
    prefix: Option<String>,
}

#[derive(Serialize)]
pub struct ListedFileBody {
    path: String,
    kind: KindBody,
    chunked: bool,
    content: String,
    download: GrantBody,
    chunks: Vec<ChunkBody>,
}

#[derive(Serialize)]
pub struct FilesBody {
    files: Vec<ListedFileBody>,
}

impl From<ListedFile> for ListedFileBody {
    fn from(file: ListedFile) -> Self {
        Self {
            path: file.path.to_string(),
            kind: file.kind.into(),
            chunked: file.chunked,
            content: file.content.to_string(),
            download: file.download.into(),
            chunks: chunk_bodies(file.chunks),
        }
    }
}

fn draft_name(text: &str) -> Result<DraftName, Problem> {
    parse("draft name", text)
}

pub async fn open(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, draft)): Params<(String, String, String)>,
) -> Result<Json<WorkspaceBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let workspace = ports
        .source_control
        .open_workspace(&caller, repository, &draft_name(&draft)?)
        .await?;
    Ok(Json(workspace.into()))
}

pub async fn read(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, draft)): Params<(String, String, String)>,
) -> Result<Json<WorkspaceBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let workspace = ports
        .source_control
        .workspace(&caller, repository, &draft_name(&draft)?)
        .await?;
    Ok(Json(workspace.into()))
}

pub async fn discard(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, draft)): Params<(String, String, String)>,
    Queried(query): Queried<DiscardQuery>,
) -> Result<StatusCode, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    ports
        .source_control
        .discard(&caller, repository, &draft_name(&draft)?, query.version)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn describe(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, draft)): Params<(String, String, String)>,
    Body(description): Body<DescriptionBody>,
) -> Result<StatusCode, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    ports
        .source_control
        .describe(
            &caller,
            repository,
            &draft_name(&draft)?,
            description.description,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn snapshot(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, draft)): Params<(String, String, String)>,
    Body(snapshot): Body<SnapshotBody>,
) -> Result<StatusCode, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let draft = draft_name(&draft)?;
    let mut edits = BTreeMap::new();
    for change in snapshot.changes {
        let path: Path = parse("path", &change.path)?;
        let edit = match change.action {
            ActionBody::File {
                kind,
                chunked,
                content,
            } => Edit::Record(Change::File(File {
                kind: kind.into(),
                chunked,
                content: parse("address", &content)?,
            })),
            ActionBody::Delete => Edit::Record(Change::Deletion),
            ActionBody::Restore => Edit::Restore,
        };
        if edits.insert(path, edit).is_some() {
            return Err(Problem::bad_request(format!(
                "the path {} is changed twice in one snapshot",
                change.path
            )));
        }
    }
    let preconditions = preconditions(snapshot.preconditions)?;
    ports
        .source_control
        .snapshot(&caller, repository, &draft, edits, preconditions)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn restore(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, draft, path)): Params<(String, String, String, String)>,
) -> Result<StatusCode, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    ports
        .source_control
        .restore(
            &caller,
            repository,
            &draft_name(&draft)?,
            &parse("path", &path)?,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn diff(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, draft)): Params<(String, String, String)>,
    Queried(query): Queried<DiffQuery>,
) -> Result<Json<DiffBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let path = query
        .path
        .as_deref()
        .map(|path| parse::<Path>("path", path))
        .transpose()?;
    let diffs = ports
        .source_control
        .diff(&caller, repository, &draft_name(&draft)?, path.as_ref())
        .await?;
    Ok(Json(DiffBody {
        diffs: diffs.into_iter().map(PathDiffBody::from).collect(),
    }))
}

pub async fn list_files(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, changeset)): Params<(String, String, String)>,
    Queried(query): Queried<FilesQuery>,
) -> Result<Json<FilesBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let changeset: Address = parse("changeset", &changeset)?;
    let prefix = parse_prefix(query.prefix.as_deref().unwrap_or_default())?;
    let files = ports
        .source_control
        .list_files(&caller, repository, changeset, &prefix)
        .await?;
    Ok(Json(FilesBody {
        files: files.into_iter().map(ListedFileBody::from).collect(),
    }))
}
