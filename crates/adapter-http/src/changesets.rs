//! A repository's changesets as the web screens read them: one changeset, a page of a first-parent
//! history, a folder's entries, and what a changeset changed. No answer names how source is stored.

use std::sync::Arc;

use app::domain::checks::summary::{ChecksState, ChecksSummary};
use app::domain::index::browsing::{About, ChangesetInfo, EntryKind, FolderEntry};
use app::domain::organisation::principal::Caller;
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::path::Path;
use app::domain::workspaces::diff::ContentDiff;
use app::port::driven::ledger::changeset_log::ChangesetLogError;
use app::port::driving::workspaces::source_control::{
    ChangesetsError, FileDiff, SourceControlError,
};
use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};

use crate::ApiState;
use crate::extract::{Authenticated, Params, Queried, find, parse, parse_prefix};
use crate::problem::Problem;
use crate::source_control::{KindBody, now};
use crate::workspace::{KindChangeBody, StatusBody};

/// The changesets a page holds where the request names no `limit`.
const DEFAULT_LIMIT: usize = 50;

/// The most changesets a page holds.
const MAX_LIMIT: usize = 100;

#[derive(Serialize)]
pub struct ActorBody {
    subject: String,
}

impl ActorBody {
    pub(crate) fn new(subject: String) -> Self {
        Self { subject }
    }
}

#[derive(Serialize)]
pub struct ChecksSummaryBody {
    state: &'static str,
    reverted: bool,
}

impl From<ChecksSummary> for ChecksSummaryBody {
    fn from(summary: ChecksSummary) -> Self {
        Self {
            state: match summary.state {
                ChecksState::Passed => "passed",
                ChecksState::Failed => "failed",
                ChecksState::Running => "running",
                ChecksState::None => "none",
            },
            reverted: summary.reverted,
        }
    }
}

/// A changeset; who made it, when and why are `null` where the caller may read none of the paths
/// it changes, and, for one that changes none, where it may not read the whole repository.
#[derive(Serialize)]
pub struct ChangesetBody {
    id: String,
    parents: Vec<String>,
    author: Option<String>,
    actor: Option<ActorBody>,
    timestamp: Option<i64>,
    message: Option<String>,
    checks: ChecksSummaryBody,
}

impl ChangesetBody {
    fn new(info: ChangesetInfo, checks: ChecksSummary) -> Self {
        let (author, actor, timestamp, message) = match info.about {
            Some(about) => (
                Some(about.author),
                about.actor.map(|subject| ActorBody { subject }),
                Some(about.timestamp),
                Some(about.message),
            ),
            None => (None, None, None, None),
        };
        Self {
            id: info.id.to_string(),
            parents: info.parents.iter().map(ToString::to_string).collect(),
            author,
            actor,
            timestamp,
            message,
            checks: checks.into(),
        }
    }
}

/// The checks of a page of changesets were summarised for fewer or more changesets than asked.
#[derive(Debug)]
struct Unsummarised {
    asked: usize,
    answered: usize,
}

impl std::fmt::Display for Unsummarised {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} checks summaries for {} changesets",
            self.answered, self.asked
        )
    }
}

impl std::error::Error for Unsummarised {}

/// The body of each of `infos`, in order, with its checks.
async fn bodies(
    ports: &ApiState,
    caller: &Caller,
    repository: RepositoryId,
    infos: Vec<ChangesetInfo>,
) -> Result<Vec<ChangesetBody>, Problem> {
    let ids: Vec<Address> = infos.iter().map(|info| info.id).collect();
    let checks = ports
        .checks
        .summaries(caller, repository, &ids, now())
        .await?;
    if checks.len() != infos.len() {
        return Err(Problem::failed(&Unsummarised {
            asked: infos.len(),
            answered: checks.len(),
        }));
    }
    Ok(infos
        .into_iter()
        .zip(checks)
        .map(|(info, checks)| ChangesetBody::new(info, checks))
        .collect())
}

/// `GET /v1/orgs/{org}/repos/{repo}/changesets/{id}`.
pub async fn get(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, id)): Params<(String, String, String)>,
) -> Result<Json<ChangesetBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let info = ports
        .source_control
        .changeset(&caller, repository, parse("address", &id)?)
        .await?;
    let mut bodies = bodies(&ports, &caller, repository, vec![info]).await?;
    bodies.pop().map(Json).ok_or_else(|| {
        Problem::failed(&Unsummarised {
            asked: 1,
            answered: 0,
        })
    })
}

#[derive(Deserialize)]
pub struct ListQuery {
    at: Option<String>,
    path: Option<String>,
    cursor: Option<String>,
    limit: Option<usize>,
}

#[derive(Serialize)]
pub struct ChangesetsBody {
    changesets: Vec<ChangesetBody>,
    next: Option<String>,
}

/// `GET /v1/orgs/{org}/repos/{repo}/changesets`.
pub async fn list(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository)): Params<(String, String)>,
    Queried(query): Queried<ListQuery>,
) -> Result<Json<ChangesetsBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(Problem::bad_request(format!(
            "limit is from 1 to {MAX_LIMIT}"
        )));
    }
    let from = match (&query.cursor, &query.at) {
        (Some(cursor), _) => Some(parse::<Address>("cursor", cursor)?),
        (None, Some(at)) => Some(parse::<Address>("address", at)?),
        (None, None) => None,
    };
    let under = parse_prefix(query.path.as_deref().unwrap_or_default())?;
    let page = ports
        .source_control
        .changesets(&caller, repository, from, &under, limit)
        .await
        // A cursor this repository did not give is a malformed request, not a thing not found.
        .map_err(|error| match (&error, &query.cursor) {
            (
                SourceControlError::Changesets(ChangesetsError::Log(ChangesetLogError::NotFound(
                    _,
                ))),
                Some(_),
            ) => Problem::bad_request("cursor is not one of this repository"),
            _ => error.into(),
        })?;
    Ok(Json(ChangesetsBody {
        changesets: bodies(&ports, &caller, repository, page.changesets).await?,
        next: page.next.map(|next| next.to_string()),
    }))
}

#[derive(Deserialize)]
pub struct TreeQuery {
    path: Option<String>,
}

/// The changeset that last changed an entry.
#[derive(Serialize)]
pub struct LastBody {
    id: String,
    author: String,
    actor: Option<ActorBody>,
    timestamp: i64,
    message: String,
}

impl LastBody {
    fn new(id: Address, about: About) -> Self {
        Self {
            id: id.to_string(),
            author: about.author,
            actor: about.actor.map(|subject| ActorBody { subject }),
            timestamp: about.timestamp,
            message: about.message,
        }
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKindBody {
    Folder,
    Regular,
    Executable,
    Symlink,
}

impl From<EntryKind> for EntryKindBody {
    fn from(kind: EntryKind) -> Self {
        match kind {
            EntryKind::Folder => Self::Folder,
            EntryKind::File(kind) => match KindBody::from(kind) {
                KindBody::Regular => Self::Regular,
                KindBody::Executable => Self::Executable,
                KindBody::Symlink => Self::Symlink,
            },
        }
    }
}

#[derive(Serialize)]
pub struct EntryBody {
    name: String,
    kind: EntryKindBody,
    last: Option<LastBody>,
}

impl From<FolderEntry> for EntryBody {
    fn from(entry: FolderEntry) -> Self {
        Self {
            name: String::from_utf8_lossy(entry.name.as_bytes()).into_owned(),
            kind: entry.kind.into(),
            last: entry
                .last
                .map(|last| LastBody::new(last.changeset, last.about)),
        }
    }
}

#[derive(Serialize)]
pub struct TreeBody {
    entries: Vec<EntryBody>,
}

/// `GET /v1/orgs/{org}/repos/{repo}/changesets/{id}/tree`.
pub async fn tree(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, id)): Params<(String, String, String)>,
    Queried(query): Queried<TreeQuery>,
) -> Result<Json<TreeBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let folder = parse_prefix(query.path.as_deref().unwrap_or_default())?;
    let entries = ports
        .source_control
        .folder(&caller, repository, parse("address", &id)?, &folder)
        .await?;
    Ok(Json(TreeBody {
        entries: entries.into_iter().map(EntryBody::from).collect(),
    }))
}

#[derive(Deserialize)]
pub struct DiffQuery {
    path: Option<String>,
    base: Option<String>,
}

/// How a file's content differs: as the draft's difference tells it, or left out for the size of
/// the whole.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum FileContentBody {
    Lines { unified: String },
    Binary,
    Kind,
    Omitted,
}

#[derive(Serialize)]
pub struct FileDiffBody {
    path: String,
    status: StatusBody,
    diff: FileContentBody,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind_change: Option<KindChangeBody>,
    added: Option<u64>,
    removed: Option<u64>,
}

impl From<FileDiff> for FileDiffBody {
    fn from(file: FileDiff) -> Self {
        Self {
            path: file.path.to_string(),
            status: file.status.into(),
            diff: match file.diff {
                Some(ContentDiff::Lines(unified)) => FileContentBody::Lines { unified },
                Some(ContentDiff::Binary) => FileContentBody::Binary,
                Some(ContentDiff::KindOnly) => FileContentBody::Kind,
                None => FileContentBody::Omitted,
            },
            kind_change: file.kind_change.map(KindChangeBody::from),
            added: file.lines.map(|lines| lines.added),
            removed: file.lines.map(|lines| lines.removed),
        }
    }
}

#[derive(Serialize)]
pub struct ChangesetDiffBody {
    base: Option<String>,
    diffs: Vec<FileDiffBody>,
}

/// `GET /v1/orgs/{org}/repos/{repo}/changesets/{id}/diff`.
pub async fn diff(
    State(ports): State<Arc<ApiState>>,
    Authenticated(caller): Authenticated,
    Params((organisation, repository, id)): Params<(String, String, String)>,
    Queried(query): Queried<DiffQuery>,
) -> Result<Json<ChangesetDiffBody>, Problem> {
    let repository = find(&ports, &caller, &organisation, &repository).await?;
    let path = query
        .path
        .as_deref()
        .map(|path| parse::<Path>("path", path))
        .transpose()?;
    let base = query
        .base
        .as_deref()
        .map(|base| parse::<Address>("address", base))
        .transpose()?;
    let diff = ports
        .source_control
        .changeset_diff(
            &caller,
            repository,
            parse("address", &id)?,
            base,
            path.as_ref(),
        )
        .await?;
    Ok(Json(ChangesetDiffBody {
        base: diff.base.map(|base| base.to_string()),
        diffs: diff.files.into_iter().map(FileDiffBody::from).collect(),
    }))
}
