//! The workspace: a draft read against its base, as its changes with their status and as a diff
//! (ADR 0048).

use std::collections::{BTreeMap, BTreeSet};

use crate::domain::ledger::changeset::Change;
use crate::domain::organisation::name::{OrganisationName, RepositoryName};
use crate::domain::organisation::principal::Caller;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::file::{File, FileKind};
use crate::domain::store::path::Path;
use crate::domain::store::upload::HeldBy;
use crate::domain::workspaces::diff::{self, ContentDiff, Side};
use crate::domain::workspaces::draft::{ChangeStatus, Draft, DraftId, Edit, Precondition};
use crate::port::driven::index::derived_data::{DerivedData, DerivedDataError};
use crate::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use crate::port::driven::organisation::authorisation_decision::AuthorisationDecision;
use crate::port::driven::organisation::membership::Access;
use crate::port::driven::store::collection_marks::CollectionMarks;
use crate::port::driven::store::content_holds::ContentHolds;
use crate::port::driven::store::object_store::{Holder, ObjectStore, ObjectStoreError};
use crate::port::driven::workspaces::draft_store::{DraftStore, DraftStoreError};
use crate::port::driving::workspaces::source_control::{
    ChangedPath, PathDiff, SourceControlError, Workspace, WorkspaceError,
};
use crate::use_case::index::read_file::file_at;
use crate::use_case::organisation::allowed_paths;
use crate::use_case::store::stored_file::{
    Defect, Nameable, chunk_addresses, chunk_downloads, first_defect,
};

/// One path a draft changes against its base.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Changed<'a> {
    pub(crate) path: &'a Path,
    pub(crate) status: ChangeStatus,
    /// The base's file at the path, if it holds one.
    pub(crate) before: Option<File>,
    pub(crate) change: Change,
}

impl Changed<'_> {
    /// The file mode the path has in the draft, or in the base where the draft deletes it.
    fn kind(&self) -> FileKind {
        match self.change {
            Change::File(file) => file.kind,
            Change::Deletion => self.before.map_or(FileKind::Regular, |file| file.kind),
        }
    }

    /// The file the draft holds at the path, if it holds one.
    fn after(&self) -> Option<File> {
        match self.change {
            Change::File(file) => Some(file),
            Change::Deletion => None,
        }
    }

    /// Whether the file [`Self::kind`] describes is chunked.
    fn chunked(&self) -> bool {
        self.after()
            .or(self.before)
            .is_some_and(|file| file.chunked)
    }
}

/// The paths `draft` changes, in path order, each with its status against the draft's base. A path
/// whose change leaves the base's file as it is is left out.
pub(crate) async fn changed<'a>(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    draft: &'a Draft,
) -> Result<Vec<Changed<'a>>, DerivedDataError> {
    let root = match draft.base {
        Some(base) => Some(derived.root(repository, base).await?),
        None => None,
    };
    let mut changed = Vec::new();
    for (path, change) in &draft.changes {
        let before = file_at(derived, repository, root, path).await?;
        if let Some(status) = ChangeStatus::of(before, *change) {
            changed.push(Changed {
                path,
                status,
                before,
                change: *change,
            });
        }
    }
    Ok(changed)
}

/// `draft` as a workspace listing `changed`, each added or modified path with a grant to download
/// its content.
pub(crate) async fn workspace(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    draft: &Draft,
    changed: &[Changed<'_>],
    expires_at: Option<i64>,
) -> Result<Workspace, WorkspaceError> {
    let mut changes = Vec::new();
    for one in changed {
        let (content, download, chunks) = match one.change {
            Change::File(file) => (
                Some(file.content),
                Some(
                    objects
                        .download_grant(repository, file.content, Holder::Client)
                        .await?,
                ),
                chunk_downloads(objects, repository, file, Holder::Client).await?,
            ),
            Change::Deletion => (None, None, Vec::new()),
        };
        changes.push(ChangedPath {
            path: one.path.clone(),
            status: one.status,
            kind: one.kind(),
            chunked: one.chunked(),
            content,
            download,
            chunks,
        });
    }
    Ok(Workspace {
        instance: draft.instance,
        version: draft.version,
        base: draft.base,
        description: draft.description.clone(),
        recorded_at: draft.recorded_at,
        expires_at,
        changes,
        actor: draft.actor.clone(),
    })
}

/// The difference from the base to the draft of each of `changed`.
pub(crate) async fn diffs(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    changed: &[Changed<'_>],
) -> Result<Vec<PathDiff>, WorkspaceError> {
    let mut diffs = Vec::new();
    for one in changed {
        let after = one.after();
        // A chunked file is binary to a diff (ADR 0082), so neither side's bytes are loaded.
        let binary = [one.before, after]
            .iter()
            .flatten()
            .any(|file| file.chunked);
        let before_side = content(objects, repository, one.before, binary).await?;
        let after_side = content(objects, repository, after, binary).await?;
        let diff = if !binary {
            diff::diff(one.path, side(&before_side), side(&after_side))
        } else if one.before.map(|file| (file.chunked, file.content))
            == after.map(|file| (file.chunked, file.content))
        {
            ContentDiff::KindOnly
        } else {
            ContentDiff::Binary
        };
        diffs.push(PathDiff {
            path: one.path.clone(),
            status: one.status,
            diff,
            kind_change: diff::kind_change(side(&before_side), side(&after_side)),
        });
    }
    Ok(diffs)
}

async fn content(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    file: Option<File>,
    unread: bool,
) -> Result<Option<(FileKind, Vec<u8>)>, WorkspaceError> {
    let Some(file) = file else {
        return Ok(None);
    };
    let bytes = if unread {
        Vec::new()
    } else {
        objects.get(repository, file.content).await?
    };
    Ok(Some((file.kind, bytes)))
}

fn side(content: &Option<(FileKind, Vec<u8>)>) -> Side<'_> {
    content
        .as_ref()
        .map(|(kind, bytes)| (*kind, bytes.as_slice()))
}

/// Records `edits` in the draft held under `draft` at the version it holds when read, reading it
/// again where another record moved it first. Each retry follows another record that succeeded.
pub(crate) async fn record_now(
    drafts: &dyn DraftStore,
    repository: RepositoryId,
    draft: &DraftId,
    edits: BTreeMap<Path, Edit>,
) -> Result<(), DraftStoreError> {
    loop {
        let held = drafts.get(repository, draft).await?;
        match drafts
            .record(
                repository,
                draft,
                held.instance,
                held.version,
                edits.clone(),
            )
            .await
        {
            Err(DraftStoreError::Moved { .. }) => {}
            recorded => return recorded,
        }
    }
}

/// Records `edits` in the draft held under `draft` as [`record_now`] does, where every one of
/// `preconditions` holds at the version it is recorded at (ADR 0103). Each attempt evaluates them
/// against the version it read, so a record that moved the draft first is checked again.
///
/// # Errors
///
/// [`WorkspaceError::PreconditionsFailed`] naming every path whose precondition does not hold,
/// with nothing recorded; otherwise why the draft could not be read or recorded.
pub(crate) async fn record_if(
    drafts: &dyn DraftStore,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    draft: &DraftId,
    preconditions: &[Precondition],
    edits: BTreeMap<Path, Edit>,
) -> Result<(), WorkspaceError> {
    loop {
        let held = drafts.get(repository, draft).await?;
        let failed = failed(derived, repository, &held, preconditions).await?;
        if !failed.is_empty() {
            return Err(WorkspaceError::PreconditionsFailed(failed));
        }
        match drafts
            .record(
                repository,
                draft,
                held.instance,
                held.version,
                edits.clone(),
            )
            .await
        {
            Err(DraftStoreError::Moved { .. }) => {}
            recorded => return Ok(recorded?),
        }
    }
}

/// The paths of `preconditions` that `draft` does not hold as they say. The base's tree is read
/// only where a precondition names a path the draft does not change.
async fn failed(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    draft: &Draft,
    preconditions: &[Precondition],
) -> Result<BTreeSet<Path>, DerivedDataError> {
    let mut root = None;
    let mut failed = BTreeSet::new();
    for precondition in preconditions {
        let Precondition::Path { path, entry } = precondition;
        let held = match draft.changes.get(path) {
            Some(Change::File(file)) => Some(*file),
            Some(Change::Deletion) => None,
            None => {
                if root.is_none() {
                    root = Some(match draft.base {
                        Some(base) => Some(derived.root(repository, base).await?),
                        None => None,
                    });
                }
                file_at(derived, repository, root.flatten(), path).await?
            }
        };
        if held != *entry {
            failed.insert(path.clone());
        }
    }
    Ok(failed)
}

/// The ports a caller's change to its draft is checked against before it is recorded, and who the
/// caller is: what it may read decides what it may name without holding it.
pub(crate) struct Recording<'a> {
    pub(crate) objects: &'a dyn ObjectStore,
    pub(crate) marks: &'a dyn CollectionMarks,
    pub(crate) holds: &'a dyn ContentHolds,
    pub(crate) drafts: &'a dyn DraftStore,
    pub(crate) derived: &'a dyn DerivedData,
    pub(crate) log: &'a dyn ChangesetLog,
    pub(crate) authorisation: &'a dyn AuthorisationDecision,
    pub(crate) caller: &'a Caller,
    pub(crate) organisation: &'a OrganisationName,
    pub(crate) name: &'a RepositoryName,
}

/// Requires that every file `edits` records in `draft` may enter a tree, with its content and
/// chunks in `repository`'s object store and each one the draft may name (ADR 0113), so that a
/// snapshot applies whole or not at all. Content the draft does not hold, or does not read at the
/// path it is recorded at, is missing whether or not it is stored; so is a file above 8 MiB that
/// the `worker` has not named for the draft (ADR 0113 "Large files").
pub(crate) async fn require_uploaded(
    ports: &Recording<'_>,
    repository: RepositoryId,
    draft: &DraftId,
    edits: &BTreeMap<Path, Edit>,
    max_file_size: u64,
) -> Result<(), SourceControlError> {
    let files: Vec<(&Path, File)> = edits
        .iter()
        .filter_map(|(path, edit)| match edit {
            Edit::Record(Change::File(file)) => Some((path, *file)),
            Edit::Record(Change::Deletion) | Edit::Restore => None,
        })
        .collect();
    let nameable = Nameable {
        holds: ports.holds,
        held_by: HeldBy::Draft(draft.clone()),
        readable: readable(ports, repository, draft, &files).await?,
    };
    let defect = first_defect(
        ports.objects,
        ports.marks,
        repository,
        files.iter().copied(),
        max_file_size,
        &nameable,
    )
    .await
    .map_err(WorkspaceError::from)?;
    match defect {
        Some((_, Defect::Missing(address))) => Err(WorkspaceError::ObjectMissing(address).into()),
        Some((file, Defect::Refused(refusal))) => {
            Err(WorkspaceError::FileRefused(file.content, refusal).into())
        }
        // Asked once each file may enter a tree, so that a list that breaks a rule is refused as
        // such and not as unnamed.
        None => match nameable
            .first_unregistered(repository, files.iter().map(|(_, file)| *file))
            .await
            .map_err(WorkspaceError::from)?
        {
            Some(list) => Err(WorkspaceError::ObjectMissing(list).into()),
            None => Ok(()),
        },
    }
}

/// What `draft` reads at the paths of `files` it may need to name without holding: those whose
/// content it does not hold, and those chunked, whose chunks a version before may keep, where the
/// caller may read them. That is the file the draft holds at the path, and the one its base holds
/// there, or `main` where the draft is not open; for a chunked one, its chunks too.
async fn readable(
    ports: &Recording<'_>,
    repository: RepositoryId,
    draft: &DraftId,
    files: &[(&Path, File)],
) -> Result<BTreeSet<Address>, SourceControlError> {
    let contents: Vec<Address> = files.iter().map(|(_, file)| file.content).collect();
    let held = ports
        .holds
        .held(repository, &HeldBy::Draft(draft.clone()), &contents)
        .await
        .map_err(|error| WorkspaceError::Objects(ObjectStoreError::Backend(error.to_string())))?;
    let wanted: Vec<&Path> = files
        .iter()
        .filter(|(_, file)| file.chunked || !held.contains(&file.content))
        .map(|(path, _)| *path)
        .collect();
    readable_at(ports, repository, draft, wanted).await
}

/// What `draft` reads at `wanted` where the caller may read it: the file the draft holds at each
/// path, and the one its base holds there, or `main` where the draft is not open; for a chunked
/// one, its chunks too.
pub(crate) async fn readable_at(
    ports: &Recording<'_>,
    repository: RepositoryId,
    draft: &DraftId,
    wanted: Vec<&Path>,
) -> Result<BTreeSet<Address>, SourceControlError> {
    let mut readable = BTreeSet::new();
    if wanted.is_empty() {
        return Ok(readable);
    }
    let paths = allowed_paths(
        ports.authorisation,
        ports.caller,
        ports.organisation,
        ports.name,
        repository,
        Access::Read,
        wanted,
    )
    .await?;
    let (open, base) = match ports.drafts.get(repository, draft).await {
        Ok(open) => {
            let base = open.base;
            (Some(open), base)
        }
        Err(DraftStoreError::NotFound(_)) => {
            let main = ports.log.read_ref(repository, Ref::Main).await;
            (None, main.map_err(WorkspaceError::from)?)
        }
        Err(error) => return Err(WorkspaceError::from(error).into()),
    };
    let root = match base {
        Some(base) => Some(
            ports
                .derived
                .root(repository, base)
                .await
                .map_err(WorkspaceError::from)?,
        ),
        None => None,
    };
    for path in &paths {
        let drafted = open.as_ref().and_then(|open| match open.changes.get(path) {
            Some(Change::File(file)) => Some(*file),
            Some(Change::Deletion) | None => None,
        });
        let based = file_at(ports.derived, repository, root, path)
            .await
            .map_err(WorkspaceError::from)?;
        for file in drafted.into_iter().chain(based) {
            readable.insert(file.content);
            let chunks = chunk_addresses(ports.objects, repository, file).await;
            readable.extend(chunks.map_err(WorkspaceError::from)?);
        }
    }
    Ok(readable)
}
