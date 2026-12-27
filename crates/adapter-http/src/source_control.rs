//! Source control: upload grants, staging, landing, reading, history and blame.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use app::domain::ledger::changeset::Change;
use app::domain::organisation::principal::Caller;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::file::{File, FileKind};
use app::domain::store::path::Path;
use app::domain::store::upload::{RegisteredFileId, UploadId};
use app::domain::workspaces::draft::Precondition;
use app::port::driven::store::content_holds::Registered;
use app::port::driven::store::object_store::{Grant, GrantMethod};
use app::port::driving::organisation::AccessError;
use app::port::driving::organisation::repositories::RepositoriesError;
use app::port::driving::store::chunk_download::ChunkDownload;
use app::port::driving::store::upload::{Acceptance, Registering, Upload, UploadAnswer};
use app::port::driving::workspaces::source_control::{
    FileBlame, LandError, Landing, SourceControlError, Walk,
};
use axum::Json;
use axum::extract::Request;
use axum::extract::State;
use axum::http::StatusCode;
use chunking::{Chunk, ChunkList};
use serde::{Deserialize, Serialize};

use crate::ApiState;
use crate::extract::{Authenticated, Body, Params, Queried, find, parse, read_up_to};
use crate::overload::Accepter;
use crate::problem::{Problem, UPGRADE};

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

impl UploadBody {
    pub(crate) fn upload(&self) -> Result<Upload, Problem> {
        Ok(Upload {
            address: parse("address", &self.address)?,
            size: self.size,
        })
    }
}

/// An upload request: the draft the contents are for and the contents, or, from a client older
/// than ADR 0113, one object, which is refused with what to do.
#[derive(Deserialize)]
#[serde(untagged)]
pub enum UploadsRequestBody {
    Current {
        draft: String,
        contents: Vec<UploadBody>,
    },
    Earlier {
        #[expect(dead_code, reason = "only its presence tells an earlier request")]
        address: String,
    },
}

/// What a holder is told of the contents it asked to upload: a grant for each it holds not, and
/// those it holds.
#[derive(Serialize)]
pub struct UploadGrantsBody {
    grants: Vec<UploadGrantBody>,
    held: Vec<String>,
}

#[derive(Serialize)]
pub struct UploadGrantBody {
    address: String,
    upload: String,
    grant: GrantBody,
}

impl From<Vec<UploadAnswer>> for UploadGrantsBody {
    fn from(answers: Vec<UploadAnswer>) -> Self {
        let mut body = Self {
            grants: Vec::new(),
            held: Vec::new(),
        };
        for answer in answers {
            match answer {
                UploadAnswer::Held(address) => body.held.push(address.to_string()),
                UploadAnswer::Granted {
                    address,
                    upload,
                    grant,
                } => body.grants.push(UploadGrantBody {
                    address: address.to_string(),
                    upload: upload.to_string(),
                    grant: grant.into(),
                }),
            }
        }
        body
    }
}

#[derive(Deserialize)]
pub struct AcceptBody {
    draft: String,
    uploads: Vec<String>,
}

/// The uploads to accept.
pub(crate) fn upload_ids(uploads: &[String]) -> Result<Vec<UploadId>, Problem> {
    uploads
        .iter()
        .map(|upload| parse("upload", upload))
        .collect()
}

/// How each upload of an acceptance was answered.
#[derive(Serialize)]
pub struct AcceptedBody {
    accepted: Vec<String>,
    missing: Vec<String>,
}

impl From<Vec<(UploadId, Acceptance)>> for AcceptedBody {
    fn from(answers: Vec<(UploadId, Acceptance)>) -> Self {
        let mut body = Self {
            accepted: Vec::new(),
            missing: Vec::new(),
        };
        for (upload, acceptance) in answers {
            match acceptance {
                Acceptance::Accepted(_) => body.accepted.push(upload.to_string()),
                Acceptance::Missing => body.missing.push(upload.to_string()),
            }
        }
        body
    }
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
    /// The id of the attempt, a UUIDv7; absent where the server is to make one.
    attempt: Option<String>,
}

#[derive(Serialize)]
pub struct LandedBody {
    changeset: String,
    position: u64,
    change: u64,
    version: u64,
    attempt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<LandedWorkspaceBody>,
}

#[derive(Serialize)]
struct LandedWorkspaceBody {
    instance: u64,
    version: u64,
}

/// What failed on the way to a landing: `busy` where what the caller may do could not be asked,
/// since nothing was judged (ADR 0115, "Answers").
fn not_landed(error: SourceControlError) -> Problem {
    if let SourceControlError::Access(AccessError::Authorisation(error))
    | SourceControlError::Land(LandError::Access(AccessError::Authorisation(error))) = &error
    {
        Problem::unjudged(error)
    } else {
        error.into()
    }
}

#[derive(Serialize)]
pub struct FileBody {
    kind: KindBody,
    chunked: bool,
    download: GrantBody,
    chunks: Vec<ChunkBody>,
}

#[derive(Deserialize)]
pub struct FileQuery {
    at: Option<String>,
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
    author: String,
    timestamp: i64,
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

pub async fn request_uploads(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
    Body(request): Body<UploadsRequestBody>,
) -> Result<Json<UploadGrantsBody>, Problem> {
    let UploadsRequestBody::Current { draft, contents } = request else {
        return Err(Problem::bad_request(UPGRADE));
    };
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let contents = contents
        .iter()
        .map(UploadBody::upload)
        .collect::<Result<_, _>>()?;
    let answers = ports
        .source_control
        .request_uploads(
            &caller,
            repository,
            &parse("draft name", &draft)?,
            contents,
            now(),
        )
        .await?;
    Ok(Json(answers.into()))
}

pub async fn accept_uploads(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
    Body(request): Body<AcceptBody>,
) -> Result<Json<AcceptedBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let draft = parse("draft name", &request.draft)?;
    let uploads = upload_ids(&request.uploads)?;
    ports
        .limits
        .accepts
        .admit(&Accepter::Draft(caller.principal().id(), repository))
        .map_err(Problem::rate_limited)?;
    let answers = ports
        .source_control
        .accept_uploads(&caller, repository, &draft, uploads, now())
        .await?;
    Ok(Json(answers.into()))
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
    let attempt = landing
        .attempt
        .map(|attempt| parse("attempt id", &attempt))
        .transpose()?;
    let repository = ports
        .repositories
        .find_repository(
            &caller,
            &parse("organisation name", &organisation)?,
            &parse("repository name", &repository)?,
        )
        .await
        .map_err(|error| match (error, attempt) {
            // It may have landed before, which only who may read the repository is told.
            (RepositoriesError::Access(AccessError::Authorisation(error)), Some(attempt)) => {
                Problem::from(LandError::Unknown { attempt }).because(&error)
            }
            (RepositoriesError::Access(error), _) => not_landed(SourceControlError::Access(error)),
            (error, _) => error.into(),
        })?;
    let landing = Landing {
        message: landing.message.unwrap_or_default(),
        timestamp: now(),
    };
    let draft = parse("draft name", &draft)?;
    let landed = ports
        .source_control
        .land(&caller, repository, &draft, landing, attempt)
        .await
        .map_err(not_landed)?;
    Ok(Json(LandedBody {
        changeset: landed.changeset.to_string(),
        position: landed.position,
        change: landed.change,
        version: landed.version,
        attempt: landed.attempt.to_string(),
        workspace: landed.workspace.map(|workspace| LandedWorkspaceBody {
            instance: workspace.instance,
            version: workspace.version,
        }),
    }))
}

pub async fn read_file(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, path)): Params<(String, String, String)>,
    Queried(query): Queried<FileQuery>,
) -> Result<Json<FileBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let at = query
        .at
        .as_deref()
        .map(|at| parse::<Address>("address", at))
        .transpose()?;
    let content = ports
        .source_control
        .read_file(&caller, repository, at, &parse("path", &path)?)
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
                author: node.author,
                timestamp: node.timestamp,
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

/// A file above 8 MiB a holder registers (ADR 0113 "Large files", ADR 0126): its size and its
/// chunks in file order, and, from a draft, the draft and the path it is to be recorded at.
#[derive(Deserialize)]
pub struct FileRegistrationBody {
    #[serde(default)]
    draft: Option<String>,
    #[serde(default)]
    path: Option<String>,
    size: u64,
    chunks: Vec<UploadBody>,
}

impl FileRegistrationBody {
    /// The body of `bytes`.
    pub(crate) fn read(bytes: &[u8]) -> Result<Self, Problem> {
        serde_json::from_slice(bytes).map_err(|error| {
            Problem::bad_request(format!("the registration is malformed: {error}"))
        })
    }

    /// The file it registers.
    pub(crate) fn file(&self) -> Result<Registering, Problem> {
        let chunks = self
            .chunks
            .iter()
            .map(|chunk| {
                let address: Address = parse("chunk address", &chunk.address)?;
                let length = u32::try_from(chunk.size).map_err(|_| {
                    Problem::bad_request(format!("chunk {address} is larger than a chunk can be"))
                })?;
                Ok(Chunk {
                    length,
                    digest: *address.digest(),
                })
            })
            .collect::<Result<Vec<_>, Problem>>()?;
        let list = ChunkList::new(chunks).map_err(|error| {
            Problem::bad_request(format!("the chunks are no chunk list: {error}"))
        })?;
        Ok(Registering {
            list,
            size: self.size,
        })
    }
}

/// Where a registered file stands.
#[derive(Serialize)]
pub struct RegisteredFileBody {
    id: String,
    state: &'static str,
    missing: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

impl RegisteredFileBody {
    pub(crate) fn new(id: RegisteredFileId, registered: Registered) -> Self {
        let (state, missing, reason) = match registered {
            Registered::Pending => ("pending", Vec::new(), None),
            Registered::Missing(missing) => (
                "missing",
                missing.iter().map(ToString::to_string).collect(),
                None,
            ),
            Registered::Refused(reason) => ("refused", Vec::new(), Some(reason)),
            Registered::Named(_) => ("accepted", Vec::new(), None),
        };
        Self {
            id: id.to_string(),
            state,
            missing,
            reason,
        }
    }
}

/// How long a file's registration is waited for, at most, in seconds.
pub(crate) const MAX_WAIT: u64 = 60;

/// How long a registration refused a place is told to wait, in seconds.
const REGISTER_AGAIN_SECONDS: u64 = 5;

/// The place to read a registration's body in, or 503 with `Retry-After` where none is free.
pub(crate) fn registration_place(ports: &ApiState) -> Result<crate::overload::Slot<'_>, Problem> {
    ports
        .limits
        .registrations
        .enter()
        .ok_or_else(|| Problem::overloaded(REGISTER_AGAIN_SECONDS))
}

/// Asks `registered` again, every `ports`' retry interval, until it is no longer pending or
/// `wait` seconds have passed, and answers it; `None` is 404.
pub(crate) async fn waiting<F, Fut, E>(
    ports: &ApiState,
    id: RegisteredFileId,
    wait: u64,
    registered: F,
) -> Result<Json<RegisteredFileBody>, Problem>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<Option<Registered>, E>>,
    Problem: From<E>,
{
    if wait > MAX_WAIT {
        return Err(Problem::bad_request(format!(
            "wait is at most {MAX_WAIT} seconds"
        )));
    }
    let hold = Duration::from_secs(wait);
    let mut waited = Duration::ZERO;
    loop {
        let Some(state) = registered().await? else {
            return Err(Problem::not_found("no such registered file"));
        };
        let remaining = hold.saturating_sub(waited);
        if state != Registered::Pending || remaining.is_zero() {
            return Ok(Json(RegisteredFileBody::new(id, state)));
        }
        let step = ports
            .settings
            .retry_interval
            .max(Duration::from_millis(1))
            .min(remaining);
        (ports.settings.pause)(step).await;
        waited += step;
    }
}

#[derive(Deserialize)]
pub struct FileWaitQuery {
    wait: Option<u64>,
}

impl FileWaitQuery {
    pub(crate) fn wait(&self) -> u64 {
        self.wait.unwrap_or(0)
    }
}

/// `POST /v1/orgs/{org}/repos/{repo}/uploads/files`: registers a file above 8 MiB for a draft. The
/// body is read only for a caller that may draft here, in a place of its own.
pub async fn register_file(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
    request: Request,
) -> Result<Json<RegisteredFileBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    ports
        .source_control
        .may_register_files(&caller, repository)
        .await?;
    let _place = registration_place(&ports)?;
    let bytes = read_up_to(request.into_body(), ports.limits.registration_bytes).await?;
    let body = FileRegistrationBody::read(&bytes)?;
    drop(bytes);
    let (Some(draft), Some(path)) = (&body.draft, &body.path) else {
        return Err(Problem::bad_request(
            "a draft's registration names its draft and path",
        ));
    };
    let draft = parse("draft name", draft)?;
    let path: Path = parse("path", path)?;
    let file = body.file()?;
    drop(body);
    let (id, registered) = ports
        .source_control
        .register_file(&caller, repository, &draft, path, file, now())
        .await?;
    Ok(Json(RegisteredFileBody::new(id, registered)))
}

/// `GET /v1/orgs/{org}/repos/{repo}/uploads/files/{id}`: where a file the caller registered for a
/// draft stands, waiting up to `wait` seconds while it is pending. Another's is 404, as one that
/// never was.
pub async fn registered_file(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, id)): Params<(String, String, String)>,
    Queried(query): Queried<FileWaitQuery>,
) -> Result<Json<RegisteredFileBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let Ok(id) = id.parse::<RegisteredFileId>() else {
        return Err(Problem::not_found("no such registered file"));
    };
    waiting(&ports, id, query.wait(), || {
        ports
            .source_control
            .registered_file(&caller, repository, id)
    })
    .await
}
