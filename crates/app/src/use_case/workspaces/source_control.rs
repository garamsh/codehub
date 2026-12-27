//! The source-control driving port, served by the upload, staging, workspace, landing, reading and
//! history use cases over the driven ports it is given. Each operation first checks, through the
//! authorisation decision, that the caller may do what it asks.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tracing::Instrument;

use crate::domain::checks::check::CheckScope;
use crate::domain::index::browsing::{ChangesetInfo, ChangesetPage, FolderEntry};
use crate::domain::ledger::changeset::{Change, Changeset};
use crate::domain::ledger::proposal::ProposalName;
use crate::domain::ledger::release::{ReleaseName, ReleaseRef};
use crate::domain::organisation::name::{DraftName, OrganisationName, RepositoryName};
use crate::domain::organisation::principal::Caller;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::path::{Path, Prefix};
use crate::domain::store::upload::{HeldBy, RegisteredFileId, UploadId};
use crate::domain::workspaces::diff::ContentDiff;
use crate::domain::workspaces::draft::{ChangeStatus, Draft, DraftId, Edit, Precondition};
use crate::observability;
use crate::port::driven::checks::cache_refs::CacheRefs;
use crate::port::driven::checks::check_definitions::CheckDefinitions;
use crate::port::driven::checks::job_queue::{JobQueue, JobQueueError};
use crate::port::driven::index::derived_data::DerivedData;
use crate::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use crate::port::driven::ledger::release_refs::ReleaseRefs;
use crate::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, Resource,
};
use crate::port::driven::organisation::membership::Access;
use crate::port::driven::organisation::repository_directory::RepositoryDirectory;
use crate::port::driven::store::collection_marks::{CollectionMarks, Unmarked};
use crate::port::driven::store::commits::Commits;
use crate::port::driven::store::content_holds::{ContentHolds, Registered};
use crate::port::driven::store::incoming_uploads::IncomingUploads;
use crate::port::driven::store::object_store::{Holder, ObjectStore};
use crate::port::driven::workspaces::draft_store::{DraftStore, DraftStoreError};
use crate::port::driving::checks::revert::{QueueChecksError, RevertError};
use crate::port::driving::organisation::AccessError;
use crate::port::driving::store::file_refusal::DEFAULT_MAX_FILE_SIZE;
use crate::port::driving::store::upload::{Acceptance, Registering, Upload, UploadAnswer};
use crate::port::driving::workspaces::source_control::{
    ChangesetDiff, DiscardError, FileBlame, FileContent, FileDiff, LandError, Landing, LineCounts,
    ListFilesError, ListedFile, MAX_DIFF_BYTES, MAX_DIFF_FILES, PathDiff, ProposalError,
    ProposalPage, ProposalSummary, Refs, ReleaseChange, ReleaseError, SourceControl,
    SourceControlError, Version, Walk, Workspace, WorkspaceError,
};
use crate::use_case::checks::tree_checks::{definitions_by_folder, tree_files};
use crate::use_case::checks::visibility::Reader;
use crate::use_case::index::blame::file_blame;
use crate::use_case::index::browsing::{
    ChangedFile, Readable, changed_files, changeset_info, changesets, folder as folder_entries,
};
use crate::use_case::index::history::history;
use crate::use_case::index::list_files::files_under;
use crate::use_case::index::read_file::read_file;
use crate::use_case::ledger::land::{LandingJudge, derive_trees, land_judged, rebase};
use crate::use_case::ledger::landing_attempts::LandingAttempts;
use crate::use_case::ledger::landing_gates::LandingGates;
use crate::use_case::ledger::proposal_refs::Proposing;
use crate::use_case::ledger::release_refs::Releasing;
use crate::use_case::organisation::{
    allowed_paths, readable_repository, require, require_draft_paths, require_drafting,
    require_paths,
};
use crate::use_case::store::kept_objects::KeptObjects;
use crate::use_case::store::large_files::{register, registered};
use crate::use_case::store::stored_file::chunk_downloads;
use crate::use_case::store::upload::{UploadPorts, accept, grant_uploads};
use crate::use_case::workspaces::close::{CloseError, close};
use crate::use_case::workspaces::workspace::{
    Changed, Recording, changed, diffs, readable_at, record_if, record_now, require_uploaded,
    workspace,
};

/// The driven ports source control is built over.
pub struct SourceControlAdapters {
    /// Stores blobs.
    pub objects: Arc<dyn ObjectStore>,
    /// The store's `incoming/`, where uploads go until they are accepted.
    pub incoming: Arc<dyn IncomingUploads>,
    /// Who holds what each accepted upload brought.
    pub holds: Arc<dyn ContentHolds>,
    /// Stores changesets and `main`.
    pub log: Arc<dyn ChangesetLog>,
    /// Stores derived data.
    pub derived: Arc<dyn DerivedData>,
    /// Stores each commit with its folders.
    pub commits: Arc<dyn Commits>,
    /// Stores drafts.
    pub drafts: Arc<dyn DraftStore>,
    /// Holds the cache refs, whose workspace refs a landing and a discard remove.
    pub cache_refs: Arc<dyn CacheRefs>,
    /// Holds the runs, which a discard cancels.
    pub queue: Arc<dyn JobQueue>,
    /// Holds the release refs.
    pub releases: Arc<dyn ReleaseRefs>,
    /// Finds a repository's organisation.
    pub directory: Arc<dyn RepositoryDirectory>,
    /// Says what callers may do.
    pub authorisation: Arc<dyn AuthorisationDecision>,
    /// Reads the check definitions, whose scope a landing that changes them asks to read
    /// (ADR 0112).
    pub definitions: Arc<dyn CheckDefinitions>,
}

/// Why the post-land checks of a landing failed after it landed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum AfterLandingError {
    /// The checks were not queued.
    Queue(QueueChecksError),
    /// The definitions could not be read and the changeset was not reverted.
    Revert(RevertError),
}

impl fmt::Display for AfterLandingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Queue(error) => write!(f, "{error}"),
            Self::Revert(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for AfterLandingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Queue(error) => Some(error),
            Self::Revert(error) => Some(error),
        }
    }
}

/// What happens after a changeset has landed on `main`.
pub trait AfterLanding: Send + Sync {
    /// Acts on `landed` having landed in `repository`, with `timestamp` as the time of anything
    /// it records.
    ///
    /// # Errors
    ///
    /// [`AfterLandingError`] where what follows the landing could not be done; the changeset has
    /// landed all the same.
    fn after_landing(
        &self,
        repository: RepositoryId,
        landed: Address,
        timestamp: i64,
    ) -> impl Future<Output = Result<(), AfterLandingError>> + Send;
}

impl<T: AfterLanding + ?Sized> AfterLanding for Arc<T> {
    async fn after_landing(
        &self,
        repository: RepositoryId,
        landed: Address,
        timestamp: i64,
    ) -> Result<(), AfterLandingError> {
        (**self).after_landing(repository, landed, timestamp).await
    }
}

/// The step after a landing that does nothing.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoAfterLanding;

impl AfterLanding for NoAfterLanding {
    async fn after_landing(
        &self,
        _repository: RepositoryId,
        _landed: Address,
        _timestamp: i64,
    ) -> Result<(), AfterLandingError> {
        Ok(())
    }
}

/// Judges a landing that changes a check file by the checks it adds or whose definition it
/// changes (ADR 0112): their author must read the scope of each, so that no check is defined to
/// print what its author may not read. A check whose definition stays is not asked about, though
/// a need's change widens its scope, so the owner of a needed check is not held by who needs it.
///
/// The definitions are read file by file, so a check file that cannot be parsed, on `main` or in
/// the landing, keeps no other file's changed checks from being judged, and a landing that fixes
/// it is judged by what it changes. A file that cannot be parsed defines no check that runs and
/// asks nothing; the landing that brings it is reverted once it lands.
struct ChangedCheckScopes<'a> {
    objects: &'a dyn ObjectStore,
    derived: &'a dyn DerivedData,
    definitions: &'a dyn CheckDefinitions,
    reader: Reader<'a>,
    repository: RepositoryId,
}

impl LandingJudge for ChangedCheckScopes<'_> {
    /// Refuses with [`AccessError::PathsDenied`] the prefixes of a changed check's own inputs its
    /// author may not read, and with [`AccessError::Denied`], naming nothing, where the scope it
    /// may not read is the whole repository or comes of a check it needs.
    async fn judge(
        &self,
        main: Option<Address>,
        changes: &BTreeMap<Path, Change>,
    ) -> Result<(), LandError> {
        let file = self.definitions.file();
        let folders: BTreeSet<Prefix> = changes
            .keys()
            .filter_map(|path| path.components().strip_suffix(file.components()))
            .map(|folder| Prefix::new(folder.to_vec()))
            .collect();
        if folders.is_empty() {
            return Ok(());
        }
        let before = match main {
            Some(main) => {
                let root = self.derived.root(self.repository, main).await?;
                tree_files(self.derived, self.repository, root).await?
            }
            None => BTreeMap::new(),
        };
        let mut after = before.clone();
        for (path, change) in changes {
            match change {
                Change::File(staged_file) => after.insert(path.clone(), *staged_file),
                Change::Deletion => after.remove(path),
            };
        }
        let old = definitions_by_folder(
            self.objects,
            self.definitions,
            self.repository,
            &before,
            Some(&folders),
        )
        .await?;
        let new = definitions_by_folder(
            self.objects,
            self.definitions,
            self.repository,
            &after,
            None,
        )
        .await?;
        let every: Vec<_> = new.values().flatten().cloned().collect();
        let mut own = BTreeSet::new();
        let mut widened = BTreeSet::new();
        for folder in &folders {
            let was = old.get(folder);
            for check in new.get(folder).into_iter().flatten() {
                if was.is_some_and(|was| was.contains(check)) {
                    continue;
                }
                own.extend(CheckScope::of(check, &[]).prefixes().cloned());
                widened.extend(CheckScope::of(check, &every).prefixes().cloned());
            }
        }
        if widened.is_empty() {
            return Ok(());
        }
        let everything: BTreeSet<Path> = after.keys().cloned().collect();
        let readable = self
            .reader
            .read([], own.iter().chain(&widened).cloned(), Some(&everything))
            .await?;
        let denied: Vec<&Prefix> = own
            .iter()
            .filter(|prefix| !readable.prefix(prefix))
            .collect();
        if denied.iter().any(|prefix| prefix.components().is_empty()) {
            return Err(AccessError::Denied(Action::Read).into());
        }
        if !denied.is_empty() {
            return Err(AccessError::PathsDenied {
                access: Access::Read,
                paths: denied
                    .into_iter()
                    .filter_map(|prefix| Path::new(prefix.components().to_vec()).ok())
                    .collect(),
            }
            .into());
        }
        if widened.iter().any(|prefix| !readable.prefix(prefix)) {
            return Err(AccessError::Denied(Action::Read).into());
        }
        Ok(())
    }
}

/// Source control over the driven ports the composition site passes to it, running `P` after
/// each landing.
pub struct SourceControlService<P = NoAfterLanding> {
    objects: Arc<dyn ObjectStore>,
    incoming: Arc<dyn IncomingUploads>,
    holds: Arc<dyn ContentHolds>,
    log: Arc<dyn ChangesetLog>,
    derived: Arc<dyn DerivedData>,
    commits: Arc<dyn Commits>,
    drafts: Arc<dyn DraftStore>,
    cache_refs: Arc<dyn CacheRefs>,
    queue: Arc<dyn JobQueue>,
    releases: Arc<dyn ReleaseRefs>,
    directory: Arc<dyn RepositoryDirectory>,
    authorisation: Arc<dyn AuthorisationDecision>,
    definitions: Arc<dyn CheckDefinitions>,
    /// The collection marks a snapshot's files are kept from collection by (ADR 0083).
    marks: Arc<dyn CollectionMarks>,
    max_upload_size: u64,
    max_file_size: u64,
    attempts: LandingAttempts,
    /// How long a workspace is held without a record; `None` where it never expires.
    idle_expiry: Option<Duration>,
    /// Whether `propose` lets a caller that may not write work in its draft (ADR 0105).
    proposers_draft: bool,
    after_landing: P,
    /// One gate per repository, held while a landing of it rebases and swaps: the landings of one
    /// repository wait for one another within this service, and not across server processes.
    gates: LandingGates,
}

impl SourceControlService {
    /// Source control over `adapters` that grants uploads of at most `max_upload_size` bytes,
    /// tries each landing as often as [`LandingAttempts::default`] says and does nothing after
    /// a landing.
    pub fn new(adapters: SourceControlAdapters, max_upload_size: u64) -> Self {
        let SourceControlAdapters {
            objects,
            incoming,
            holds,
            log,
            derived,
            commits,
            drafts,
            cache_refs,
            queue,
            releases,
            directory,
            authorisation,
            definitions,
        } = adapters;
        Self {
            objects,
            incoming,
            holds,
            log,
            derived,
            commits,
            drafts,
            cache_refs,
            queue,
            releases,
            directory,
            authorisation,
            definitions,
            marks: Arc::new(Unmarked),
            max_upload_size,
            max_file_size: DEFAULT_MAX_FILE_SIZE,
            attempts: LandingAttempts::new(LandingAttempts::DEFAULT),
            idle_expiry: None,
            proposers_draft: false,
            after_landing: NoAfterLanding,
            gates: LandingGates::new(),
        }
    }
}

impl<P> SourceControlService<P> {
    /// This source control with each landing that lost the compare-and-swap on `main` tried at
    /// most `attempts` times.
    #[must_use]
    pub fn with_landing_attempts(self, attempts: LandingAttempts) -> Self {
        Self { attempts, ..self }
    }

    /// This source control keeping from collection, by `marks`, the files a snapshot records and
    /// the objects a landing writes (ADR 0083). Until this is called nothing is kept, which is
    /// right only where nothing collects.
    #[must_use]
    pub fn with_collection_marks(self, marks: Arc<dyn CollectionMarks>) -> Self {
        Self {
            objects: Arc::new(KeptObjects {
                objects: self.objects,
                marks: Arc::clone(&marks),
            }),
            marks,
            ..self
        }
    }

    /// This source control recording files of at most `max_file_size` bytes.
    #[must_use]
    pub fn with_max_file_size(self, max_file_size: u64) -> Self {
        Self {
            max_file_size,
            ..self
        }
    }

    /// This source control telling each workspace that it expires after `idle` without a record,
    /// or never where `idle` is `None`, which is what it tells until this is called.
    #[must_use]
    pub fn with_idle_expiry(self, idle: Option<Duration>) -> Self {
        Self {
            idle_expiry: idle,
            ..self
        }
    }

    /// This source control letting a caller that holds `propose` and may not write work in its
    /// draft on the paths it may read, where `enabled` (ADR 0105). Until this is called, a draft
    /// asks `write` alone, which is what a decision point that does not know `propose` needs:
    /// asking it there would fail every denied write as a server error (ADR 0033).
    #[must_use]
    pub fn with_proposers_drafting(self, enabled: bool) -> Self {
        Self {
            proposers_draft: enabled,
            ..self
        }
    }

    /// This source control running `after_landing` after each landing.
    #[must_use]
    pub fn with_after_landing<N>(self, after_landing: N) -> SourceControlService<N> {
        let Self {
            objects,
            incoming,
            holds,
            log,
            derived,
            commits,
            drafts,
            cache_refs,
            queue,
            releases,
            directory,
            authorisation,
            definitions,
            marks,
            max_upload_size,
            max_file_size,
            attempts,
            idle_expiry,
            proposers_draft,
            gates,
            after_landing: _,
        } = self;
        SourceControlService {
            objects,
            incoming,
            holds,
            log,
            derived,
            commits,
            drafts,
            cache_refs,
            queue,
            releases,
            directory,
            authorisation,
            definitions,
            marks,
            max_upload_size,
            max_file_size,
            attempts,
            idle_expiry,
            proposers_draft,
            after_landing,
            gates,
        }
    }
}

impl<P> SourceControlService<P> {
    /// The paths among those the caller may read that landing `changes`, made on `base`, on
    /// `main` would refuse as conflicting.
    async fn conflicts_with(
        &self,
        readable: &Readable<'_>,
        repository: RepositoryId,
        base: Option<Address>,
        main: Option<Address>,
        changes: BTreeMap<Path, Change>,
    ) -> Result<Vec<Path>, SourceControlError> {
        let rebased = rebase(
            &*self.objects,
            &*self.log,
            &*self.derived,
            repository,
            base,
            main,
            changes,
        )
        .await;
        // A file where the other side has a folder is found only as the trees are derived.
        let refused = match rebased {
            Ok(changes) => {
                let landing = Changeset {
                    parents: main.into_iter().collect(),
                    author: String::new(),
                    timestamp: 0,
                    message: String::new(),
                    changes,
                };
                derive_trees(&*self.derived, repository, &landing)
                    .await
                    .map(drop)
            }
            Err(error) => Err(error),
        };
        match refused {
            Ok(()) => Ok(Vec::new()),
            Err(LandError::Conflicts(conflicts)) => {
                Ok(readable.filter(conflicts.into_keys().collect()).await?)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// The organisation of `repository` and its name there, where `caller` may read it.
    async fn names(
        &self,
        caller: &Caller,
        repository: RepositoryId,
    ) -> Result<(OrganisationName, RepositoryName), AccessError> {
        readable_repository(&*self.directory, &*self.authorisation, caller, repository).await
    }

    /// Requires `access` for `caller` on `path` in `repository`.
    async fn require_path(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        access: Access,
        path: &Path,
    ) -> Result<(), AccessError> {
        let (organisation, name) = self.names(caller, repository).await?;
        require_paths(
            &*self.authorisation,
            caller,
            &organisation,
            &name,
            repository,
            access,
            [path],
        )
        .await
    }

    /// Requires that `caller` may work in its own draft of `repository` (ADR 0105).
    async fn require_drafting(
        &self,
        caller: &Caller,
        repository: RepositoryId,
    ) -> Result<(), AccessError> {
        let (organisation, name) = self.names(caller, repository).await?;
        require_drafting(
            &*self.authorisation,
            self.proposers_draft,
            caller,
            &Resource::Repository {
                organisation,
                name,
                repository,
            },
        )
        .await
    }

    /// The ports uploads are granted and accepted through.
    fn uploads(&self) -> UploadPorts {
        UploadPorts {
            incoming: Arc::clone(&self.incoming),
            objects: Arc::clone(&self.objects),
            marks: Arc::clone(&self.marks),
            holds: Arc::clone(&self.holds),
        }
    }

    /// Requires that every file `edits` records in `caller`'s draft `draft` may enter a tree, and
    /// is content the draft may name (ADR 0113).
    async fn require_uploaded(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        edits: &BTreeMap<Path, Edit>,
    ) -> Result<(), SourceControlError> {
        let (organisation, name) = self.names(caller, repository).await?;
        let recording = Recording {
            objects: &*self.objects,
            marks: &*self.marks,
            holds: &*self.holds,
            drafts: &*self.drafts,
            derived: &*self.derived,
            log: &*self.log,
            authorisation: &*self.authorisation,
            caller,
            organisation: &organisation,
            name: &name,
        };
        require_uploaded(
            &recording,
            repository,
            &draft_id(caller, draft),
            edits,
            self.max_file_size,
        )
        .await
    }

    /// Requires that `caller` may change every one of `paths` in its own draft of `repository`
    /// (ADR 0105).
    async fn require_draft_paths<'p>(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        paths: impl IntoIterator<Item = &'p Path>,
    ) -> Result<(), AccessError> {
        let (organisation, name) = self.names(caller, repository).await?;
        require_draft_paths(
            &*self.authorisation,
            self.proposers_draft,
            caller,
            &organisation,
            &name,
            repository,
            paths,
        )
        .await
    }

    /// Requires that `caller` may read every path `preconditions` name, so that a precondition
    /// is refused as reading its path would be and tells nothing the caller could not read
    /// (ADR 0103).
    async fn require_readable(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        preconditions: &[Precondition],
    ) -> Result<(), AccessError> {
        if preconditions.is_empty() {
            return Ok(());
        }
        let (organisation, name) = self.names(caller, repository).await?;
        require_paths(
            &*self.authorisation,
            caller,
            &organisation,
            &name,
            repository,
            Access::Read,
            preconditions.iter().map(Precondition::path),
        )
        .await
    }

    /// Requires that `caller` may `release` on `repository`, which it may read.
    async fn require_release(
        &self,
        caller: &Caller,
        repository: RepositoryId,
    ) -> Result<(), AccessError> {
        let (organisation, name) = self.names(caller, repository).await?;
        require(
            &*self.authorisation,
            caller,
            Action::Release,
            &Resource::Repository {
                organisation,
                name,
                repository,
            },
        )
        .await
    }

    /// Requires that `caller` may `propose` on `repository`, which it may read, and returns the
    /// organisation of `repository` and its name there.
    async fn require_propose(
        &self,
        caller: &Caller,
        repository: RepositoryId,
    ) -> Result<(OrganisationName, RepositoryName), AccessError> {
        let (organisation, name) = self.names(caller, repository).await?;
        require(
            &*self.authorisation,
            caller,
            Action::Propose,
            &Resource::Repository {
                organisation: organisation.clone(),
                name: name.clone(),
                repository,
            },
        )
        .await?;
        Ok((organisation, name))
    }

    fn proposing(&self) -> Proposing<'_> {
        Proposing {
            log: &*self.log,
            derived: &*self.derived,
            commits: &*self.commits,
            objects: &*self.objects,
        }
    }

    fn releasing(&self) -> Releasing<'_> {
        Releasing {
            log: &*self.log,
            derived: &*self.derived,
            releases: &*self.releases,
        }
    }
}

impl<P> SourceControlService<P> {
    /// `draft` as a workspace, where `caller` may read every path it changes.
    async fn read_workspace(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        organisation: &OrganisationName,
        name: &RepositoryName,
        draft: &Draft,
    ) -> Result<Workspace, SourceControlError> {
        let changed = changed(&*self.derived, repository, draft)
            .await
            .map_err(WorkspaceError::from)?;
        require_paths(
            &*self.authorisation,
            caller,
            organisation,
            name,
            repository,
            Access::Read,
            changed.iter().map(|one| one.path),
        )
        .await?;
        let expires_at = self.idle_expiry.map(|idle| {
            let idle = i64::try_from(idle.as_secs()).unwrap_or(i64::MAX);
            draft.recorded_at.saturating_add(idle)
        });
        Ok(workspace(&*self.objects, repository, draft, &changed, expires_at).await?)
    }
}

fn draft_id(caller: &Caller, draft: &DraftName) -> DraftId {
    DraftId {
        principal: caller.principal().id(),
        name: draft.clone(),
    }
}

/// The files the changeset `id` differs from `base` in, or from nothing, that the reader may read,
/// in path order; `path` alone where given.
async fn readable_changes(
    derived: &dyn DerivedData,
    readable: &Readable<'_>,
    repository: RepositoryId,
    base: Option<Address>,
    id: Address,
    path: Option<&Path>,
) -> Result<Vec<ChangedFile>, SourceControlError> {
    let before = match base {
        Some(base) => Some(derived.root(repository, base).await?),
        None => None,
    };
    let after = derived.root(repository, id).await?;
    let mut files = changed_files(derived, repository, before, after).await?;
    files.retain(|file| path.is_none_or(|path| file.path == *path));
    let readable_paths = readable
        .filter(files.iter().map(|file| file.path.clone()).collect())
        .await?;
    files.retain(|file| readable_paths.binary_search(&file.path).is_ok());
    Ok(files)
}

/// What each of `files` is to a difference.
fn changed_of(files: &[ChangedFile]) -> Vec<Changed<'_>> {
    files
        .iter()
        .filter_map(|file| {
            let change = file.after.map_or(Change::Deletion, Change::File);
            Some(Changed {
                path: &file.path,
                status: ChangeStatus::of(file.before, change)?,
                before: file.before,
                change,
            })
        })
        .collect()
}

/// The lines `changed` adds and removes, a file that is not text counting none; `None` beyond
/// [`MAX_DIFF_FILES`] files, whose content is not read.
async fn line_totals(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    changed: &[Changed<'_>],
) -> Result<Option<LineCounts>, SourceControlError> {
    if changed.len() > MAX_DIFF_FILES {
        return Ok(None);
    }
    let mut total = LineCounts {
        added: 0,
        removed: 0,
    };
    // One file at a time, so no more than one file's content is held at once.
    for one in changed {
        for one in diffs(objects, repository, std::slice::from_ref(one)).await? {
            if let Some(lines) = LineCounts::of(&one.diff) {
                total.added += lines.added;
                total.removed += lines.removed;
            }
        }
    }
    Ok(Some(total))
}

#[async_trait::async_trait]
impl<P: AfterLanding> SourceControl for SourceControlService<P> {
    async fn request_uploads(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        contents: Vec<Upload>,
        now: i64,
    ) -> Result<Vec<UploadAnswer>, SourceControlError> {
        self.require_drafting(caller, repository).await?;
        Ok(grant_uploads(
            &self.uploads(),
            repository,
            &HeldBy::Draft(draft_id(caller, draft)),
            &BTreeSet::new(),
            Holder::Client,
            &contents,
            self.max_upload_size,
            now,
        )
        .await?)
    }

    async fn accept_uploads(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        uploads: Vec<UploadId>,
        now: i64,
    ) -> Result<Vec<(UploadId, Acceptance)>, SourceControlError> {
        self.require_drafting(caller, repository).await?;
        Ok(accept(
            &self.uploads(),
            repository,
            &HeldBy::Draft(draft_id(caller, draft)),
            &uploads,
            now,
        )
        .await?)
    }

    async fn may_register_files(
        &self,
        caller: &Caller,
        repository: RepositoryId,
    ) -> Result<(), SourceControlError> {
        Ok(self.require_drafting(caller, repository).await?)
    }

    async fn register_file(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        path: Path,
        file: Registering,
        now: i64,
    ) -> Result<(RegisteredFileId, Registered), SourceControlError> {
        self.require_drafting(caller, repository).await?;
        let (organisation, name) = self.names(caller, repository).await?;
        let recording = Recording {
            objects: &*self.objects,
            marks: &*self.marks,
            holds: &*self.holds,
            drafts: &*self.drafts,
            derived: &*self.derived,
            log: &*self.log,
            authorisation: &*self.authorisation,
            caller,
            organisation: &organisation,
            name: &name,
        };
        let draft = draft_id(caller, draft);
        let readable = readable_at(&recording, repository, &draft, vec![&path]).await?;
        Ok(register(
            &self.uploads(),
            repository,
            &HeldBy::Draft(draft),
            &readable,
            file,
            self.max_file_size,
            now,
        )
        .await?)
    }

    async fn registered_file(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        id: RegisteredFileId,
    ) -> Result<Option<Registered>, SourceControlError> {
        self.require_drafting(caller, repository).await?;
        let principal = caller.principal().id();
        let holder = |held_by: &HeldBy| matches!(held_by, HeldBy::Draft(draft) if draft.principal == principal);
        Ok(registered(&self.uploads(), repository, holder, id).await?)
    }

    async fn stage(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        path: Path,
        change: Change,
        preconditions: Vec<Precondition>,
    ) -> Result<(), SourceControlError> {
        self.require_draft_paths(caller, repository, [&path])
            .await?;
        self.require_readable(caller, repository, &preconditions)
            .await?;
        let edits = BTreeMap::from([(path, Edit::Record(change))]);
        self.require_uploaded(caller, repository, draft, &edits)
            .await?;
        let draft = draft_id(caller, draft);
        let base = self
            .log
            .read_ref(repository, Ref::Main)
            .await
            .map_err(WorkspaceError::from)?;
        self.drafts
            .open(repository, &draft, base, caller.actor())
            .await
            .map_err(WorkspaceError::from)?;
        record_if(
            &*self.drafts,
            &*self.derived,
            repository,
            &draft,
            &preconditions,
            edits,
        )
        .await?;
        Ok(())
    }

    async fn open_workspace(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
    ) -> Result<Workspace, SourceControlError> {
        let (organisation, name) = self.names(caller, repository).await?;
        require_drafting(
            &*self.authorisation,
            self.proposers_draft,
            caller,
            &Resource::Repository {
                organisation: organisation.clone(),
                name: name.clone(),
                repository,
            },
        )
        .await?;
        let base = self
            .log
            .read_ref(repository, Ref::Main)
            .await
            .map_err(WorkspaceError::from)?;
        let opened = self
            .drafts
            .open(repository, &draft_id(caller, draft), base, caller.actor())
            .await
            .map_err(WorkspaceError::from)?;
        self.read_workspace(caller, repository, &organisation, &name, &opened)
            .await
    }

    async fn workspace(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
    ) -> Result<Workspace, SourceControlError> {
        let (organisation, name) = self.names(caller, repository).await?;
        let held = self
            .drafts
            .get(repository, &draft_id(caller, draft))
            .await
            .map_err(WorkspaceError::from)?;
        self.read_workspace(caller, repository, &organisation, &name, &held)
            .await
    }

    async fn describe(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        description: String,
    ) -> Result<(), SourceControlError> {
        let (organisation, name) = self.names(caller, repository).await?;
        require_drafting(
            &*self.authorisation,
            self.proposers_draft,
            caller,
            &Resource::Repository {
                organisation,
                name,
                repository,
            },
        )
        .await?;
        self.drafts
            .describe(repository, &draft_id(caller, draft), description)
            .await
            .map_err(WorkspaceError::from)?;
        Ok(())
    }

    async fn discard(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        version: u64,
    ) -> Result<(), SourceControlError> {
        let (organisation, name) = self.names(caller, repository).await?;
        require_drafting(
            &*self.authorisation,
            self.proposers_draft,
            caller,
            &Resource::Repository {
                organisation,
                name,
                repository,
            },
        )
        .await?;
        let draft = draft_id(caller, draft);
        let held = self
            .drafts
            .get(repository, &draft)
            .await
            .map_err(WorkspaceError::from)?;
        // A stale version cancels nothing.
        if held.version != version {
            return Err(WorkspaceError::from(DraftStoreError::Moved {
                current: held.version,
            })
            .into());
        }
        let runs = self
            .queue
            .open_runs(repository, draft.principal, &draft.name, held.instance)
            .await
            .map_err(DiscardError::Runs)?;
        for run in runs {
            match self.queue.cancel_run(run).await {
                // A run being written back cannot be cancelled; its write finds the instance
                // closed.
                Ok(_) | Err(JobQueueError::Finished(_) | JobQueueError::NotFound(_)) => {}
                Err(error) => return Err(DiscardError::Runs(error).into()),
            }
        }
        close(
            &*self.drafts,
            &*self.cache_refs,
            repository,
            &draft,
            held.instance,
            version,
        )
        .await
        .map_err(|error| match error {
            CloseError::Drafts(error) => WorkspaceError::from(error).into(),
            CloseError::CacheRefs(error) => DiscardError::CacheRefs(error).into(),
        })
    }

    async fn snapshot(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        edits: BTreeMap<Path, Edit>,
        preconditions: Vec<Precondition>,
    ) -> Result<(), SourceControlError> {
        self.require_draft_paths(caller, repository, edits.keys())
            .await?;
        self.require_readable(caller, repository, &preconditions)
            .await?;
        self.require_uploaded(caller, repository, draft, &edits)
            .await?;
        record_if(
            &*self.drafts,
            &*self.derived,
            repository,
            &draft_id(caller, draft),
            &preconditions,
            edits,
        )
        .await?;
        Ok(())
    }

    async fn restore(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        path: &Path,
    ) -> Result<(), SourceControlError> {
        self.require_draft_paths(caller, repository, [path]).await?;
        record_now(
            &*self.drafts,
            repository,
            &draft_id(caller, draft),
            BTreeMap::from([(path.clone(), Edit::Restore)]),
        )
        .await
        .map_err(WorkspaceError::from)?;
        Ok(())
    }

    async fn diff(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        path: Option<&Path>,
    ) -> Result<Vec<PathDiff>, SourceControlError> {
        let (organisation, name) = self.names(caller, repository).await?;
        let held = self
            .drafts
            .get(repository, &draft_id(caller, draft))
            .await
            .map_err(WorkspaceError::from)?;
        let mut changed = changed(&*self.derived, repository, &held)
            .await
            .map_err(WorkspaceError::from)?;
        changed.retain(|one| path.is_none_or(|wanted| one.path == wanted));
        require_paths(
            &*self.authorisation,
            caller,
            &organisation,
            &name,
            repository,
            Access::Read,
            changed.iter().map(|one| one.path),
        )
        .await?;
        Ok(diffs(&*self.objects, repository, &changed).await?)
    }

    async fn list_files(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        changeset: Address,
        prefix: &Prefix,
    ) -> Result<Vec<ListedFile>, SourceControlError> {
        let (organisation, name) = self.names(caller, repository).await?;
        let root = self
            .derived
            .root(repository, changeset)
            .await
            .map_err(ListFilesError::from)?;
        let files = files_under(&*self.derived, repository, root, prefix)
            .await
            .map_err(ListFilesError::from)?;
        let readable = allowed_paths(
            &*self.authorisation,
            caller,
            &organisation,
            &name,
            repository,
            Access::Read,
            files.iter().map(|(path, _)| path),
        )
        .await?;
        let mut listed = Vec::new();
        for (path, file) in files
            .into_iter()
            .filter(|(path, _)| readable.contains(path))
        {
            listed.push(ListedFile {
                path,
                kind: file.kind,
                chunked: file.chunked,
                content: file.content,
                download: self
                    .objects
                    .download_grant(repository, file.content, Holder::Client)
                    .await
                    .map_err(ListFilesError::from)?,
                chunks: chunk_downloads(&*self.objects, repository, file, Holder::Client)
                    .await
                    .map_err(ListFilesError::from)?,
            });
        }
        Ok(listed)
    }

    async fn land(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        landing: Landing,
    ) -> Result<Address, SourceControlError> {
        let (organisation, name) = self.names(caller, repository).await?;
        let draft = draft_id(caller, draft);
        let staged = self
            .drafts
            .get(repository, &draft)
            .await
            .map_err(LandError::from)?;
        require_paths(
            &*self.authorisation,
            caller,
            &organisation,
            &name,
            repository,
            Access::Write,
            staged.changes.keys(),
        )
        .await
        .map_err(LandError::from)?;
        let landing = if landing.message.is_empty() {
            Landing {
                message: staged.description.clone(),
                ..landing
            }
        } else {
            landing
        };
        let timestamp = landing.timestamp;
        let instance = staged.instance;
        let version = staged.version;
        // The gate covers the attempts at the swap alone (ADR 0039). The draft was read before it,
        // so removing the draft after it orders nothing a landing reads.
        let landed = {
            let arrival = self.gates.reach(repository);
            let reached = Instant::now();
            let one_at_a_time = arrival
                .pass()
                .instrument(tracing::info_span!("landing.gate_wait"))
                .await;
            let passed = Instant::now();
            observability::landing_gate_waited(passed - reached);
            let judge = ChangedCheckScopes {
                objects: &*self.objects,
                derived: &*self.derived,
                definitions: &*self.definitions,
                reader: Reader::new(
                    &*self.authorisation,
                    caller,
                    &organisation,
                    &name,
                    repository,
                ),
                repository,
            };
            let landed = land_judged(
                &*self.objects,
                &*self.log,
                &*self.derived,
                &*self.commits,
                repository,
                &caller.author(),
                staged,
                landing,
                self.attempts,
                &judge,
            )
            .await;
            drop(one_at_a_time);
            observability::landing_gate_held(passed.elapsed());
            landed?
        };
        // A record committed after the draft was read moves its version: the draft and its
        // instance stay open for the next landing, and the landing is answered as it landed.
        // Before `after_landing`, whose failure returns early: the instance is closed either way.
        match close(
            &*self.drafts,
            &*self.cache_refs,
            repository,
            &draft,
            instance,
            version,
        )
        .await
        {
            Ok(()) | Err(CloseError::Drafts(DraftStoreError::Moved { .. })) => {}
            Err(CloseError::Drafts(error)) => return Err(LandError::from(error).into()),
            Err(CloseError::CacheRefs(error)) => return Err(LandError::from(error).into()),
        }
        self.after_landing
            .after_landing(repository, landed, timestamp)
            .await
            .map_err(|error| LandError::ChecksNotQueued {
                landed,
                cause: error.to_string(),
            })?;
        Ok(landed)
    }

    async fn read_file(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        at: Option<Address>,
        path: &Path,
    ) -> Result<FileContent, SourceControlError> {
        self.require_path(caller, repository, Access::Read, path)
            .await?;
        Ok(read_file(
            &*self.objects,
            &*self.log,
            &*self.derived,
            repository,
            at,
            path,
        )
        .await?)
    }

    async fn history(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        at: Option<Address>,
        path: &Path,
        walk: Walk,
    ) -> Result<Vec<Version>, SourceControlError> {
        self.require_path(caller, repository, Access::Read, path)
            .await?;
        Ok(history(&*self.log, &*self.derived, repository, at, path, walk).await?)
    }

    async fn blame(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        at: Address,
        path: &Path,
    ) -> Result<FileBlame, SourceControlError> {
        self.require_path(caller, repository, Access::Read, path)
            .await?;
        Ok(file_blame(
            &*self.objects,
            &*self.log,
            &*self.derived,
            repository,
            at,
            path,
        )
        .await?)
    }

    async fn changeset(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        id: Address,
    ) -> Result<ChangesetInfo, SourceControlError> {
        let (organisation, name) = self.names(caller, repository).await?;
        let readable = Readable::of(
            &*self.authorisation,
            caller,
            &organisation,
            &name,
            repository,
        )
        .await?;
        changeset_info(&*self.log, &readable, repository, id).await
    }

    async fn changesets(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        from: Option<Address>,
        under: &Prefix,
        limit: usize,
    ) -> Result<ChangesetPage, SourceControlError> {
        let (organisation, name) = self.names(caller, repository).await?;
        let from = match from {
            Some(from) => from,
            None => match self.log.read_ref(repository, Ref::Main).await? {
                Some(main) => main,
                None => {
                    return Ok(ChangesetPage {
                        changesets: Vec::new(),
                        next: None,
                    });
                }
            },
        };
        let readable = Readable::of(
            &*self.authorisation,
            caller,
            &organisation,
            &name,
            repository,
        )
        .await?;
        changesets(&*self.log, &readable, repository, from, under, limit).await
    }

    async fn folder(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        id: Address,
        folder: &Prefix,
    ) -> Result<Vec<FolderEntry>, SourceControlError> {
        let (organisation, name) = self.names(caller, repository).await?;
        let readable = Readable::of(
            &*self.authorisation,
            caller,
            &organisation,
            &name,
            repository,
        )
        .await?;
        folder_entries(
            &*self.log,
            &*self.derived,
            &readable,
            repository,
            id,
            folder,
        )
        .await
    }

    async fn changeset_diff(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        id: Address,
        base: Option<Address>,
        path: Option<&Path>,
    ) -> Result<ChangesetDiff, SourceControlError> {
        let (organisation, name) = self.names(caller, repository).await?;
        let readable = Readable::of(
            &*self.authorisation,
            caller,
            &organisation,
            &name,
            repository,
        )
        .await?;
        let base = match base {
            Some(base) => Some(base),
            None => self.log.get(repository, id).await?.parents.first().copied(),
        };
        let files = readable_changes(&*self.derived, &readable, repository, base, id, path).await?;
        let changed = changed_of(&files);
        // More files than are answered whole: no content is read, so the answer costs what the
        // list of them does.
        if path.is_none() && changed.len() > MAX_DIFF_FILES {
            let files = changed
                .into_iter()
                .map(|one| FileDiff {
                    path: one.path.clone(),
                    status: one.status,
                    diff: None,
                    kind_change: None,
                    lines: None,
                })
                .collect();
            return Ok(ChangesetDiff { base, files });
        }
        // One file at a time, so no more than one file's content and the difference answered are
        // held at once.
        let mut files: Vec<FileDiff> = Vec::new();
        let mut bytes = 0;
        for one in &changed {
            for one in diffs(&*self.objects, repository, std::slice::from_ref(one)).await? {
                if path.is_none()
                    && let ContentDiff::Lines(unified) = &one.diff
                {
                    bytes += unified.len();
                }
                let lines = LineCounts::of(&one.diff);
                files.push(FileDiff {
                    path: one.path,
                    status: one.status,
                    diff: (bytes <= MAX_DIFF_BYTES).then_some(one.diff),
                    kind_change: one.kind_change,
                    lines,
                });
            }
            if bytes > MAX_DIFF_BYTES {
                for file in &mut files {
                    file.diff = None;
                }
            }
        }
        Ok(ChangesetDiff { base, files })
    }

    async fn proposals(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        after: Option<&ProposalName>,
        limit: usize,
    ) -> Result<ProposalPage, SourceControlError> {
        let (organisation, name) = self.names(caller, repository).await?;
        let readable = Readable::of(
            &*self.authorisation,
            caller,
            &organisation,
            &name,
            repository,
        )
        .await?;
        // Every reader of the repository is listed every proposal, so which of them a page holds
        // says nothing of what it may not read.
        let mut refs = self.log.proposal_refs(repository).await?.into_iter();
        let listed: Vec<_> = refs
            .by_ref()
            .filter(|(name, _)| after.is_none_or(|after| name > after))
            .take(limit)
            .collect();
        let next = match (refs.next(), listed.last()) {
            (Some(_), Some((last, _))) => Some(last.clone()),
            (Some(_), None) | (None, _) => None,
        };
        let main = self.log.read_ref(repository, Ref::Main).await?;
        let mut proposals = Vec::with_capacity(listed.len());
        for (name, id) in listed {
            let info: ChangesetInfo =
                changeset_info::<SourceControlError>(&*self.log, &readable, repository, id).await?;
            let base = info.parents.first().copied();
            let files =
                readable_changes(&*self.derived, &readable, repository, base, id, None).await?;
            let changed = changed_of(&files);
            // Only the changes the caller may read are tried, so what the proposal does
            // elsewhere is neither named nor counted as a conflict (ADR 0112).
            let tried = changed
                .iter()
                .map(|one| (one.path.clone(), one.change))
                .collect();
            let conflicts = self
                .conflicts_with(&readable, repository, base, main, tried)
                .await?;
            proposals.push(ProposalSummary {
                conflicts,
                name,
                changeset: id,
                about: info.about,
                files: changed.len(),
                lines: line_totals(&*self.objects, repository, &changed).await?,
            });
        }
        Ok(ProposalPage { proposals, next })
    }

    async fn refs(
        &self,
        caller: &Caller,
        repository: RepositoryId,
    ) -> Result<Refs, SourceControlError> {
        let (organisation, name) = self.names(caller, repository).await?;
        let folders = self.log.folder_refs(repository).await;
        let mut folders = folders.map_err(ReleaseError::from)?;
        let releases = self.releases.list(repository).await;
        let mut releases = releases.map_err(ReleaseError::from)?;
        let readable = allowed_paths(
            &*self.authorisation,
            caller,
            &organisation,
            &name,
            repository,
            Access::Read,
            folders.keys().chain(
                releases
                    .iter()
                    .filter_map(|release| release.folder.as_ref()),
            ),
        )
        .await?;
        // A ref of a folder is listed to those who read the folder; a ref of none, like `main`
        // and `last-green`, to every reader of the repository.
        folders.retain(|folder, _| readable.contains(folder));
        releases.retain(|release| {
            let folder = release.folder.as_ref();
            folder.is_none_or(|folder| readable.contains(folder))
        });
        let main = self.log.read_ref(repository, Ref::Main).await;
        let last_green = self.log.read_ref(repository, Ref::LastGreen).await;
        let proposals = self.log.proposal_refs(repository).await;
        Ok(Refs {
            main: main.map_err(ReleaseError::from)?,
            last_green: last_green.map_err(ReleaseError::from)?,
            folders,
            releases,
            proposals: proposals.map_err(ReleaseError::from)?,
        })
    }

    async fn put_release_ref(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        name: &ReleaseName,
        change: ReleaseChange,
    ) -> Result<ReleaseRef, SourceControlError> {
        self.require_release(caller, repository).await?;
        Ok(self.releasing().put(repository, name, change).await?)
    }

    async fn delete_release_ref(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        name: &ReleaseName,
        expected: Address,
    ) -> Result<(), SourceControlError> {
        self.require_release(caller, repository).await?;
        Ok(self.releasing().delete(repository, name, expected).await?)
    }

    async fn put_proposal_ref(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        name: &ProposalName,
        draft: &DraftName,
        expected: Option<Address>,
        landing: Landing,
    ) -> Result<Address, SourceControlError> {
        let (organisation, repository_name) = self.require_propose(caller, repository).await?;
        let staged = self
            .drafts
            .get(repository, &draft_id(caller, draft))
            .await
            .map_err(ProposalError::from)?;
        // What the proposal shows, its readers may read too: the proposer reads every path it
        // puts forward.
        require_paths(
            &*self.authorisation,
            caller,
            &organisation,
            &repository_name,
            repository,
            Access::Read,
            staged.changes.keys(),
        )
        .await?;
        let landing = if landing.message.is_empty() {
            Landing {
                message: staged.description.clone(),
                ..landing
            }
        } else {
            landing
        };
        Ok(self
            .proposing()
            .put(
                repository,
                name,
                &caller.author(),
                staged,
                landing,
                expected,
            )
            .await?)
    }

    async fn delete_proposal_ref(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        name: &ProposalName,
        expected: Address,
    ) -> Result<(), SourceControlError> {
        self.require_propose(caller, repository).await?;
        Ok(self.proposing().delete(repository, name, expected).await?)
    }
}
