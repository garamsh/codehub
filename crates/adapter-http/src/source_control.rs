//! Source control: upload grants, staging, landing, reading, history and blame.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use app::domain::access::principal::Caller;
use app::domain::source::address::Address;
use app::domain::source::changeset::Change;
use app::domain::source::draft::Precondition;
use app::domain::source::file::{File, FileKind};
use app::domain::tenancy::repository::RepositoryId;
use app::port::driven::source::object_store::{Grant, GrantMethod};
use app::port::driving::source::chunk_download::ChunkDownload;
use app::port::driving::source::source_control::{FileBlame, Landing, Walk};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::ApiState;
use crate::extract::{Authenticated, Body, Params, Queried, find, parse};
use crate::problem::Problem;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KindBody {
    Regular,
    Executable,
    Symlink,
}

impl From<FileKind> for KindBody {
    fn from(kind: FileKind) -> Self {
        match kind {
            FileKind::Regular => Self::Regular,
            FileKind::Executable => Self::Executable,
            FileKind::Symlink => Self::Symlink,
        }
    }
}

impl From<KindBody> for FileKind {
    fn from(kind: KindBody) -> Self {
        match kind {
            KindBody::Regular => Self::Regular,
            KindBody::Executable => Self::Executable,
            KindBody::Symlink => Self::Symlink,
        }
    }
}

#[derive(Serialize)]
pub struct HeaderBody {
    name: String,
    value: String,
}

#[derive(Serialize)]
pub struct GrantBody {
    url: String,
    method: &'static str,
    headers: Vec<HeaderBody>,
    expires_at: i64,
}

impl From<Grant> for GrantBody {
    fn from(grant: Grant) -> Self {
        Self {
            url: grant.url,
            method: match grant.method {
                GrantMethod::Get => "GET",
                GrantMethod::Put => "PUT",
            },
            headers: grant
                .headers
                .into_iter()
                .map(|(name, value)| HeaderBody { name, value })
                .collect(),
            expires_at: grant.expires_at,
        }
    }
}

/// One chunk of a chunked file, with the permission to download it.
#[derive(Serialize)]
pub struct ChunkBody {
    address: String,
    download: GrantBody,
}

/// The bodies of `chunks`, in file order.
pub(crate) fn chunk_bodies(chunks: Vec<ChunkDownload>) -> Vec<ChunkBody> {
    chunks
        .into_iter()
        .map(|chunk| ChunkBody {
            address: chunk.address.to_string(),
            download: chunk.download.into(),
        })
        .collect()
}

#[derive(Deserialize)]
pub struct UploadBody {
    address: String,
    size: u64,
}

#[derive(Deserialize)]
pub struct StageBody {
    kind: KindBody,
    #[serde(default)]
    chunked: bool,
    content: String,
    /// What must hold for the stage to be recorded (ADR 0103); absent for nothing.
    #[serde(default, rename = "if")]
    preconditions: Vec<PreconditionBody>,
}

/// A precondition of a write to a draft, tagged by its `type` (ADR 0103). A type the server does
/// not know fails the body, so it is answered 400 and never ignored.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum PreconditionBody {
    Path {
        path: String,
        /// Required, `null` for nothing at the path; `deserialize_with` keeps an absent field from
        /// reading as `null`.
        #[serde(deserialize_with = "Option::deserialize")]
        entry: Option<EntryBody>,
    },
}

#[derive(Deserialize)]
pub struct EntryBody {
    kind: KindBody,
    /// Whether the file is stored as chunks (ADR 0082); absent for a whole blob.
    #[serde(default)]
    chunked: bool,
    content: String,
}

/// The preconditions `bodies` state.
pub(crate) fn preconditions(bodies: Vec<PreconditionBody>) -> Result<Vec<Precondition>, Problem> {
    bodies
        .into_iter()
        .map(|body| match body {
            PreconditionBody::Path { path, entry } => Ok(Precondition::Path {
                path: parse("path", &path)?,
                entry: match entry {
                    Some(entry) => Some(File {
                        kind: entry.kind.into(),
                        chunked: entry.chunked,
                        content: parse("address", &entry.content)?,
                    }),
                    None => None,
                },
            }),
        })
        .collect()
}

#[derive(Deserialize)]
pub struct LandBody {
    /// Absent or empty: the landing takes the workspace's description.
    message: Option<String>,
}

#[derive(Serialize)]
pub struct LandedBody {
    changeset: String,
}

#[derive(Serialize)]
pub struct FileBody {
    kind: KindBody,
    chunked: bool,
    download: GrantBody,
    chunks: Vec<ChunkBody>,
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    at: Option<String>,
    /// Follow only each version's first previous version.
    #[serde(default)]
    first_parent: bool,
}

#[derive(Serialize)]
pub struct VersionBody {
    changeset: String,
    path: String,
    kind: KindBody,
    chunked: bool,
    content: String,
    previous: Vec<String>,
    message: String,
}

#[derive(Serialize)]
pub struct HistoryBody {
    versions: Vec<VersionBody>,
}

#[derive(Serialize)]
pub struct BlameLineBody {
    changeset: String,
    author: String,
    timestamp: i64,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum BlameBody {
    Lines { lines: Vec<BlameLineBody> },
    Binary,
}

impl From<FileBlame> for BlameBody {
    fn from(blame: FileBlame) -> Self {
        match blame {
            FileBlame::Lines(lines) => Self::Lines {
                lines: lines
                    .into_iter()
                    .map(|line| BlameLineBody {
                        changeset: line.changeset.to_string(),
                        author: line.author,
                        timestamp: line.timestamp,
                    })
                    .collect(),
            },
            FileBlame::Binary => Self::Binary,
        }
    }
}

/// The server's current time, in seconds since 1970-01-01T00:00:00Z.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

pub async fn request_upload(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
    Body(upload): Body<UploadBody>,
) -> Result<Json<GrantBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let address = parse("address", &upload.address)?;
    let grant = ports
        .source_control
        .request_upload(&caller, repository, address, upload.size)
        .await?;
    Ok(Json(grant.into()))
}

pub async fn stage_file(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, draft, path)): Params<(String, String, String, String)>,
    Body(file): Body<StageBody>,
) -> Result<StatusCode, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let change = Change::File(File {
        kind: file.kind.into(),
        chunked: file.chunked,
        content: parse("address", &file.content)?,
    });
    let preconditions = preconditions(file.preconditions)?;
    stage(
        &ports,
        &caller,
        repository,
        &draft,
        &path,
        change,
        preconditions,
    )
    .await
}

pub async fn stage_deletion(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, draft, path)): Params<(String, String, String, String)>,
) -> Result<StatusCode, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    stage(
        &ports,
        &caller,
        repository,
        &draft,
        &path,
        Change::Deletion,
        Vec::new(),
    )
    .await
}

async fn stage(
    ports: &ApiState,
    caller: &Caller,
    repository: RepositoryId,
    draft: &str,
    path: &str,
    change: Change,
    preconditions: Vec<Precondition>,
) -> Result<StatusCode, Problem> {
    ports
        .source_control
        .stage(
            caller,
            repository,
            &parse("draft name", draft)?,
            parse("path", path)?,
            change,
            preconditions,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn land(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, draft)): Params<(String, String, String)>,
    Body(landing): Body<LandBody>,
) -> Result<Json<LandedBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let landing = Landing {
        message: landing.message.unwrap_or_default(),
        timestamp: now(),
    };
    let changeset = ports
        .source_control
        .land(&caller, repository, &parse("draft name", &draft)?, landing)
        .await?;
    Ok(Json(LandedBody {
        changeset: changeset.to_string(),
    }))
}

pub async fn read_file(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, path)): Params<(String, String, String)>,
) -> Result<Json<FileBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let content = ports
        .source_control
        .read_file(&caller, repository, &parse("path", &path)?)
        .await?;
    Ok(Json(FileBody {
        kind: content.kind.into(),
        chunked: content.chunked,
        download: content.download.into(),
        chunks: chunk_bodies(content.chunks),
    }))
}

pub async fn history(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, path)): Params<(String, String, String)>,
    Queried(query): Queried<HistoryQuery>,
) -> Result<Json<HistoryBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let at = query
        .at
        .as_deref()
        .map(|at| parse::<Address>("address", at))
        .transpose()?;
    let walk = if query.first_parent {
        Walk::FirstPrevious
    } else {
        Walk::Every
    };
    let versions = ports
        .source_control
        .history(&caller, repository, at, &parse("path", &path)?, walk)
        .await?;
    Ok(Json(HistoryBody {
        versions: versions
            .into_iter()
            .map(|node| VersionBody {
                changeset: node.changeset.to_string(),
                path: node.path.to_string(),
                kind: node.file.kind.into(),
                chunked: node.file.chunked,
                content: node.file.content.to_string(),
                previous: node.previous.iter().map(ToString::to_string).collect(),
                message: node.message,
            })
            .collect(),
    }))
}

pub async fn blame(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, id, path)): Params<(String, String, String, String)>,
) -> Result<Json<BlameBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let blame = ports
        .source_control
        .blame(
            &caller,
            repository,
            parse("address", &id)?,
            &parse("path", &path)?,
        )
        .await?;
    Ok(Json(blame.into()))
}
