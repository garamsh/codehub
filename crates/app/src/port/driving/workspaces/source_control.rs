//! Source control: objects uploaded, drafts staged and landed on `main`, and files and history
//! read back, each within one repository. A draft is also the caller's workspace (ADR 0048): opened,
//! described, snapshotted, restored and diffed.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use ledger::domain::field::{FieldError, Id};
use ledger::port::driven::ledger::LedgerError;

use crate::domain::index::browsing::{About, ChangesetInfo, ChangesetPage, FolderEntry};
use crate::domain::index::file_version::FileVersionError;
use crate::domain::ledger::changeset::Change;
use crate::domain::ledger::merge::FileConflict;
use crate::domain::ledger::proposal::ProposalName;
use crate::domain::ledger::release::{RefNameError, ReleaseName, ReleaseRef};
use crate::domain::organisation::actor::Actor;
use crate::domain::organisation::name::DraftName;
use crate::domain::organisation::principal::Caller;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::derivation::DerivationError;
use crate::domain::store::encoding::EncodeError;
use crate::domain::store::file::{File, FileKind};
use crate::domain::store::path::{Path, Prefix};
use crate::domain::store::tree::DeriveError;
use crate::domain::store::upload::{RegisteredFileId, UploadId};
use crate::domain::workspaces::diff::{ContentDiff, KindChange};
use crate::domain::workspaces::draft::{ChangeStatus, Edit, Instance, Precondition};
use crate::port::driven::checks::cache_refs::CacheRefsError;
use crate::port::driven::checks::job_queue::JobQueueError;
use crate::port::driven::index::derived_data::DerivedDataError;
use crate::port::driven::ledger::changeset_log::ChangesetLogError;
use crate::port::driven::ledger::release_refs::ReleaseRefsError;
use crate::port::driven::store::content_holds::ContentHoldsError;
use crate::port::driven::store::content_holds::Registered;
use crate::port::driven::store::object_store::{Grant, ObjectStoreError};
use crate::port::driven::workspaces::draft_store::DraftStoreError;
use crate::port::driving::organisation::AccessError;
use crate::port::driving::store::chunk_download::ChunkDownload;
use crate::port::driving::store::file_refusal::FileRefusal;
use crate::port::driving::store::upload::{
    Acceptance, Registering, Upload, UploadAnswer, UploadsError,
};

/// What the outside asks of the application's source control, for a caller. A caller with no read
/// on a repository is told it does not exist ([`AccessError::RepositoryNotFound`]), as for one
/// that does not.
#[async_trait::async_trait]
pub trait SourceControl: Send + Sync {
    /// What the caller's draft `draft` is told of each of `contents` at `now`, in seconds since
    /// 1970-01-01T00:00:00Z: what it holds already is not granted again, and its hold is taken
    /// anew; every other is granted an upload of its own, to `repository`'s `incoming/`, whether
    /// or not the store holds it (ADR 0113). The draft need not be open.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] where `caller` may not work in a draft of `repository`, and
    /// [`SourceControlError::Upload`], naming why no grant was issued; a size above the server's
    /// maximum is one.
    async fn request_uploads(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        contents: Vec<Upload>,
        now: i64,
    ) -> Result<Vec<UploadAnswer>, SourceControlError>;

    /// Accepts each of `uploads` for the caller's draft `draft` at `now`, in seconds since
    /// 1970-01-01T00:00:00Z, answering each in order: the draft then holds what each brought, and
    /// may record it (ADR 0113). An upload granted to another, or to none, is missing alike.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] as for [`SourceControl::request_uploads`], and
    /// [`SourceControlError::Upload`], naming why the uploads were not accepted.
    async fn accept_uploads(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        uploads: Vec<UploadId>,
        now: i64,
    ) -> Result<Vec<(UploadId, Acceptance)>, SourceControlError>;

    /// Whether the caller may register files for its drafts in `repository`, which it is asked
    /// before the body of a registration, which can be large, is read.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] as for [`SourceControl::request_uploads`].
    async fn may_register_files(
        &self,
        caller: &Caller,
        repository: RepositoryId,
    ) -> Result<(), SourceControlError>;

    /// Registers, for the caller's draft `draft` at `now`, in seconds since 1970-01-01T00:00:00Z,
    /// the file above 8 MiB that `file` describes, to be recorded at `path`, and answers its id and
    /// where it stands; registered again, the same file has the same id (ADR 0113 "Large files",
    /// ADR 0126). Each chunk must be held by the draft, uploaded for it under a grant that still
    /// stands, or be one of the file the draft or its base holds at `path` where the caller may read
    /// it now; otherwise it is answered missing. The `worker` then names the file, and only then may
    /// the draft record it.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] as for [`SourceControl::request_uploads`], and
    /// [`SourceControlError::Upload`] where the file exceeds the largest the server takes.
    async fn register_file(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        path: Path,
        file: Registering,
        now: i64,
    ) -> Result<(RegisteredFileId, Registered), SourceControlError>;

    /// Where the file `id`, which the caller registered for one of its drafts, stands; `None` where
    /// it registered none of that id, whether or not another did.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] as for [`SourceControl::request_uploads`].
    async fn registered_file(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        id: RegisteredFileId,
    ) -> Result<Option<Registered>, SourceControlError>;

    /// Records `change` at `path` in the caller's draft `draft`, creating the draft on `main` as it
    /// stands now where it does not exist, where every one of `preconditions` holds at the version
    /// it is recorded at (ADR 0103). A file's content must be held by the draft, by an accepted
    /// upload, or be what the draft or its base holds at that path (ADR 0113).
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] where `caller` may not write `path` or may not read a path a
    /// precondition names, and [`SourceControlError::Workspace`], naming why the change was not
    /// staged; a file whose content was not uploaded is [`WorkspaceError::ObjectMissing`], and a
    /// precondition that does not hold is [`WorkspaceError::PreconditionsFailed`].
    async fn stage(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        path: Path,
        change: Change,
        preconditions: Vec<Precondition>,
    ) -> Result<(), SourceControlError>;

    /// The caller's workspace `draft`, created with its base at `main` as it stands now, or with
    /// no base where `main` is unset, when the caller has none of that name; a workspace the caller
    /// has keeps its own base.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] where `caller` may not write to `repository` or may not read
    /// a path the workspace changes, and [`SourceControlError::Workspace`], naming why it could not
    /// be read.
    async fn open_workspace(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
    ) -> Result<Workspace, SourceControlError>;

    /// The caller's workspace `draft`: its base, its description and each path it changes.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] where `caller` may not read a path the workspace changes, and
    /// [`SourceControlError::Workspace`], naming why it could not be read; a missing workspace is
    /// [`DraftStoreError::NotFound`].
    async fn workspace(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
    ) -> Result<Workspace, SourceControlError>;

    /// Sets the description of the caller's workspace `draft`.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] where `caller` may not write to `repository`, and
    /// [`SourceControlError::Workspace`] with [`DraftStoreError::NotFound`] where the caller has no
    /// such workspace.
    async fn describe(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        description: String,
    ) -> Result<(), SourceControlError>;

    /// Applies every edit to the caller's workspace `draft`, or none of them, where every one of
    /// `preconditions` holds at the version they are recorded at (ADR 0103). A file's content must
    /// already be uploaded.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] naming every path `caller` may not write, or else every path
    /// a precondition names that it may not read, and [`SourceControlError::Workspace`], naming
    /// why the snapshot was not applied; a file whose content was not uploaded is
    /// [`WorkspaceError::ObjectMissing`], and preconditions that do not hold are
    /// [`WorkspaceError::PreconditionsFailed`], naming every path whose precondition failed.
    async fn snapshot(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        edits: BTreeMap<Path, Edit>,
        preconditions: Vec<Precondition>,
    ) -> Result<(), SourceControlError>;

    /// Returns `path` of the caller's workspace `draft` to the base's file, or to none where the
    /// base holds none. A path the workspace does not change is left as it is.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] where `caller` may not write `path`, and
    /// [`SourceControlError::Workspace`] with [`DraftStoreError::NotFound`] where the caller has no
    /// such workspace.
    async fn restore(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        path: &Path,
    ) -> Result<(), SourceControlError>;

    /// The difference of each path the caller's workspace `draft` changes, or of `path` alone where
    /// it is given, from the base to the workspace.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] where `caller` may not read a path the workspace changes, and
    /// [`SourceControlError::Workspace`], naming why it could not be computed.
    async fn diff(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        path: Option<&Path>,
    ) -> Result<Vec<PathDiff>, SourceControlError>;

    /// Every file under `prefix` in the changeset `changeset` that `caller` may read, in path
    /// order. A file it may not read is left out with nothing to tell it exists (ADR 0064).
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] where `caller` may not read the repository or a decision
    /// could not be made, and [`SourceControlError::ListFiles`], naming why the listing could not
    /// be made; an unknown changeset is [`DerivedDataError::NotFound`].
    async fn list_files(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        changeset: Address,
        prefix: &Prefix,
    ) -> Result<Vec<ListedFile>, SourceControlError>;

    /// Lands the caller's draft `draft` on `main`, removes it, and returns what landed. The caller
    /// is the changeset's author; a landing with an empty message takes the draft's description as
    /// its message.
    ///
    /// `attempt` is the id of this landing, unique among the caller's, and is made here where it is
    /// none. Asked again with it, a landing that landed answers what it did, though more was
    /// recorded in the draft since: that stays in the draft and does not land (ADR 0128).
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Land`], naming why the draft did not land, with
    /// [`AccessError::PathsDenied`] naming every path the draft changes that `caller` may not
    /// write and [`LandError::AttemptReused`] an `attempt` that did something else; nothing moves
    /// `main` on an error, except that a failure to remove the draft is reported after `main`
    /// advanced and that [`LandError::Unknown`] says it is not known.
    async fn land(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        landing: Landing,
        attempt: Option<Id>,
    ) -> Result<Landed, SourceControlError>;

    /// Closes the caller's workspace `draft` without landing it, where its version is `version`,
    /// cancelling first each of its runs that has not ended (ADR 0075).
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] where `caller` may not write the repository,
    /// [`SourceControlError::Workspace`] with [`DraftStoreError::NotFound`] where the caller has no
    /// such workspace and with [`DraftStoreError::Moved`] where its version is not `version`, and
    /// [`SourceControlError::Discard`] where its runs or cache refs could not be dealt with.
    async fn discard(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        draft: &DraftName,
        version: u64,
    ) -> Result<(), SourceControlError>;

    /// The file at `path` as of the changeset `at`, or in `main` where `at` is `None`: its kind
    /// and a grant to download its content.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] where `caller` may not read `path`, and
    /// [`SourceControlError::ReadFile`], naming why the file could not be read.
    async fn read_file(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        at: Option<Address>,
        path: &Path,
    ) -> Result<FileContent, SourceControlError>;

    /// The versions of `path` as of the changeset `at`, or as of `main` where `at` is `None`,
    /// newest first, each with its changeset's author, timestamp and landing message.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] where `caller` may not read `path`, and
    /// [`SourceControlError::History`], naming why the history could not be read.
    async fn history(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        at: Option<Address>,
        path: &Path,
        walk: Walk,
    ) -> Result<Vec<Version>, SourceControlError>;

    /// Which version introduced each line of the file at `path` as of the changeset `at`.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] where `caller` may not read `path`, and
    /// [`SourceControlError::Blame`], naming why there is no blame.
    async fn blame(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        at: Address,
        path: &Path,
    ) -> Result<FileBlame, SourceControlError>;

    /// The changeset `id`: its parents, and who made it, when and why where the caller may read a
    /// path it changes against its first parent (ADR 0112), or where it changes none.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] where `caller` may not read the repository or a decision
    /// could not be made, and [`SourceControlError::Changesets`] with
    /// [`ChangesetLogError::NotFound`] for an unknown changeset.
    async fn changeset(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        id: Address,
    ) -> Result<ChangesetInfo, SourceControlError>;

    /// Up to `limit` changesets from `from`, or from `main` where it is `None`, following first
    /// parents, newest first: those that change a path `under` covers which `caller` may read,
    /// and, where `under` covers every path, those that change none.
    /// A page ends after [`WALK_LIMIT`](crate::domain::index::browsing::WALK_LIMIT) changesets read, and says where the next starts; it is
    /// empty while `main` is unset.
    ///
    /// # Errors
    ///
    /// As [`SourceControl::changeset`].
    async fn changesets(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        from: Option<Address>,
        under: &Prefix,
        limit: usize,
    ) -> Result<ChangesetPage, SourceControlError>;

    /// The entries of the folder `folder` in the changeset `id` that `caller` is shown, in name
    /// order, each with the changeset that last changed a path it may read there, looked for
    /// among [`WALK_LIMIT`](crate::domain::index::browsing::WALK_LIMIT) changesets along first parents. A file is shown where the caller may
    /// read it, a folder where it may read a file under it (ADR 0064). A
    /// path that names no folder there, or one with nothing shown, has no entries.
    ///
    /// # Errors
    ///
    /// As [`SourceControl::changeset`], with [`DerivedDataError::NotFound`] for a changeset whose
    /// tree is not derived.
    async fn folder(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        id: Address,
        folder: &Prefix,
    ) -> Result<Vec<FolderEntry>, SourceControlError>;

    /// The difference of the changeset `id` from `base`, or from its first parent where `base` is
    /// `None`, or from nothing for a first changeset: each file it differs in that `caller` may
    /// read, or `path` alone where given, with the lines added and removed. Without `path`, beyond
    /// [`MAX_DIFF_FILES`] such files no content is read, and each file is answered by its path and
    /// status alone; beyond [`MAX_DIFF_BYTES`] of difference each file's difference is left out
    /// and its counts kept.
    ///
    /// # Errors
    ///
    /// As [`SourceControl::folder`], with [`SourceControlError::Workspace`] where a file's content
    /// could not be read.
    async fn changeset_diff(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        id: Address,
        base: Option<Address>,
        path: Option<&Path>,
    ) -> Result<ChangesetDiff, SourceControlError>;

    /// Up to `limit` of `repository`'s proposals in name order, from the first after `after`, each
    /// with what its changeset changes of the files `caller` may read (ADR 0112).
    ///
    /// # Errors
    ///
    /// As [`SourceControl::changeset_diff`].
    async fn proposals(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        after: Option<&ProposalName>,
        limit: usize,
    ) -> Result<ProposalPage, SourceControlError>;

    /// The refs of `repository` the caller may read: `main`, `last-green`, the last-green of each
    /// folder it may read, the release refs and the proposal refs.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] where `caller` may not read the repository or a decision
    /// could not be made, and [`SourceControlError::Release`], naming why the refs could not be
    /// read.
    async fn refs(
        &self,
        caller: &Caller,
        repository: RepositoryId,
    ) -> Result<Refs, SourceControlError>;

    /// Creates or moves the release ref `release/<name>` as `change` says, and returns it as it
    /// then is (ADR 0074).
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] where `caller` may not `release` on `repository`, and
    /// [`SourceControlError::Release`], naming why the ref was not changed.
    async fn put_release_ref(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        name: &ReleaseName,
        change: ReleaseChange,
    ) -> Result<ReleaseRef, SourceControlError>;

    /// Deletes the release ref `release/<name>` where it points at `expected`. The name may be
    /// created again.
    ///
    /// # Errors
    ///
    /// As [`SourceControl::put_release_ref`].
    async fn delete_release_ref(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        name: &ReleaseName,
        expected: Address,
    ) -> Result<(), SourceControlError>;

    /// Makes a changeset of the caller's draft `draft` on the draft's base, authored by the
    /// caller, and points the proposal ref `proposal/<name>` at it: creates the ref where
    /// `expected` is `None`, and moves it from `expected` otherwise (ADR 0105). The draft stays
    /// open, and `main` does not move. A proposal with an empty message takes the draft's
    /// description as its message. Returns the changeset's identifier.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] where `caller` may not `propose` on `repository`, with
    /// [`AccessError::PathsDenied`] naming every path the draft changes that it may not read, and
    /// [`SourceControlError::Proposal`], naming why the ref was not changed; nothing is changed on
    /// an error.
    async fn put_proposal_ref(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        name: &ProposalName,
        draft: &DraftName,
        expected: Option<Address>,
        landing: Landing,
    ) -> Result<Address, SourceControlError>;

    /// Deletes the proposal ref `proposal/<name>` where it points at `expected`. The name may be
    /// created again.
    ///
    /// # Errors
    ///
    /// [`SourceControlError::Access`] where `caller` may not `propose` on `repository`, and
    /// [`SourceControlError::Proposal`], naming why the ref was not deleted.
    async fn delete_proposal_ref(
        &self,
        caller: &Caller,
        repository: RepositoryId,
        name: &ProposalName,
        expected: Address,
    ) -> Result<(), SourceControlError>;
}

/// A proposal as a reader of its repository sees it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProposalSummary {
    /// Its name.
    pub name: ProposalName,
    /// The changeset its ref points at.
    pub changeset: Address,
    /// Who made it, when and why; `None` where the reader may read none of the paths it changes
    /// (ADR 0112).
    pub about: Option<About>,
    /// The files it changes of those the reader may read.
    pub files: usize,
    /// The lines it adds and removes in those files; `None` beyond [`MAX_DIFF_FILES`] of them.
    pub lines: Option<LineCounts>,
    /// Of the files it changes that the reader may read, those landing it on `main` as it is now
    /// would refuse as conflicting, in path order; `None` beyond [`MAX_DIFF_FILES`] of them,
    /// where they are not worked out.
    pub conflicts: Option<Vec<Path>>,
}

/// One page of a repository's proposals.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProposalPage {
    /// The proposals, in name order.
    pub proposals: Vec<ProposalSummary>,
    /// The name the next page starts after; `None` where the list ends.
    pub next: Option<ProposalName>,
}

/// The refs of a repository as one read of them found them.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Refs {
    /// Where `main` points; `None` before the first landing.
    pub main: Option<Address>,
    /// Where `last-green` points; `None` before a changeset passed.
    pub last_green: Option<Address>,
    /// The last-green of each folder that has one and that the caller may read.
    pub folders: BTreeMap<Path, Address>,
    /// The release refs, in name order.
    pub releases: Vec<ReleaseRef>,
    /// The proposal refs, in name order, with the changeset each points at.
    pub proposals: BTreeMap<ProposalName, Address>,
}

/// What is asked of one release ref. A folder is named only when the ref is created, and is kept
/// after.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ReleaseChange {
    /// Create the ref at `target`.
    Create {
        /// The changeset the ref is to point at.
        target: Address,
        /// The folder whose last-green is to bound the ref; where `None`, the repository's.
        folder: Option<Path>,
    },
    /// Move the ref from `expected` forward to `target`.
    Move {
        /// Where the caller expects the ref to point.
        expected: Address,
        /// The changeset the ref is to point at.
        target: Address,
    },
}

/// Why a release ref was not read or changed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ReleaseError {
    /// The ref is not as the caller expected: it points elsewhere, exists where it was to be
    /// created, or is gone.
    Moved {
        /// Where it points; `None` where there is none of that name.
        current: Option<Address>,
    },
    /// The repository has no release ref of this name to delete.
    Missing(ReleaseName),
    /// The name is not one a release may be created under now (ADR 0112).
    Name(RefNameError),
    /// The repository holds a release ref whose name is a folder of the new one's, or lies under
    /// it; carries that name. Git could not hold both as tags (ADR 0112).
    Nested(ReleaseName),
    /// The target is not where the ref points or after it on `main`.
    Backward {
        /// Where the ref points.
        current: Address,
    },
    /// The target is not on `main`'s first-parent chain at or before the bounding last-green.
    NotGreen {
        /// Where the bounding last-green points; `None` while nothing has passed.
        last_green: Option<Address>,
    },
    /// The changeset log failed, or holds no changeset the check passed through.
    Log(ChangesetLogError),
    /// Derived data failed.
    Derived(DerivedDataError),
    /// The release refs failed.
    Refs(ReleaseRefsError),
}

impl fmt::Display for ReleaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Moved {
                current: Some(current),
            } => write!(f, "the release ref is at {current}"),
            Self::Moved { current: None } => f.write_str("there is no such release ref"),
            Self::Missing(name) => write!(f, "there is no release ref {name}"),
            Self::Name(error) => write!(f, "{error}"),
            Self::Nested(held) => write!(
                f,
                "the release ref {held} is a folder of this name or lies under it"
            ),
            Self::Backward { current } => {
                write!(
                    f,
                    "a release ref only moves forward on main, from {current}"
                )
            }
            Self::NotGreen {
                last_green: Some(last_green),
            } => write!(
                f,
                "the target is not on main at or before last-green, {last_green}"
            ),
            Self::NotGreen { last_green: None } => f.write_str("there is no last-green yet"),
            Self::Log(error) => write!(f, "{error}"),
            Self::Derived(error) => write!(f, "{error}"),
            Self::Refs(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ReleaseError {}

impl From<ChangesetLogError> for ReleaseError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}

impl From<DerivedDataError> for ReleaseError {
    fn from(error: DerivedDataError) -> Self {
        Self::Derived(error)
    }
}

impl From<ReleaseRefsError> for ReleaseError {
    fn from(error: ReleaseRefsError) -> Self {
        match error {
            ReleaseRefsError::Moved { current } => Self::Moved { current },
            ReleaseRefsError::Nested(held) => Self::Nested(held),
            ReleaseRefsError::Backend(_) => Self::Refs(error),
        }
    }
}

/// Why a proposal ref was not changed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ProposalError {
    /// The ref is not as the caller expected: it points elsewhere, exists where it was to be
    /// created, or is gone.
    Moved {
        /// Where it points; `None` where there is none of that name.
        current: Option<Address>,
    },
    /// The repository has no proposal ref of this name to delete.
    Missing(ProposalName),
    /// The name is not one a proposal may be created under now (ADR 0112).
    Name(RefNameError),
    /// The caller's draft could not be read.
    Drafts(DraftStoreError),
    /// The draft's changeset could not be made: its tree could not be derived, a file stands
    /// against a directory, or it has no encoding.
    Changeset(LandError),
    /// The changeset log failed.
    Log(ChangesetLogError),
    /// Derived data failed.
    Derived(DerivedDataError),
}

impl fmt::Display for ProposalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Moved {
                current: Some(current),
            } => write!(f, "the proposal ref is at {current}"),
            Self::Moved { current: None } => f.write_str("there is no such proposal ref"),
            Self::Missing(name) => write!(f, "there is no proposal ref {name}"),
            Self::Name(error) => write!(f, "{error}"),
            Self::Drafts(error) => write!(f, "{error}"),
            Self::Changeset(error) => write!(f, "{error}"),
            Self::Log(error) => write!(f, "{error}"),
            Self::Derived(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ProposalError {}

impl From<ChangesetLogError> for ProposalError {
    fn from(error: ChangesetLogError) -> Self {
        match error {
            ChangesetLogError::RefMoved { current } => Self::Moved { current },
            ChangesetLogError::NotFound(_)
            | ChangesetLogError::Encode(_)
            | ChangesetLogError::Backend(_) => Self::Log(error),
        }
    }
}

impl From<DerivedDataError> for ProposalError {
    fn from(error: DerivedDataError) -> Self {
        Self::Derived(error)
    }
}

impl From<DraftStoreError> for ProposalError {
    fn from(error: DraftStoreError) -> Self {
        Self::Drafts(error)
    }
}

impl From<LandError> for ProposalError {
    fn from(error: LandError) -> Self {
        Self::Changeset(error)
    }
}

/// Why source control did not do what it was asked.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SourceControlError {
    /// The caller may not do it.
    Access(AccessError),
    /// Uploads were not granted or accepted.
    Upload(UploadsError),
    /// The draft did not land.
    Land(LandError),
    /// The file could not be read.
    ReadFile(ReadFileError),
    /// The history could not be read.
    History(HistoryError),
    /// The blame could not be read.
    Blame(BlameError),
    /// The workspace could not be read or changed.
    Workspace(WorkspaceError),
    /// The files could not be listed.
    ListFiles(ListFilesError),
    /// The workspace was not discarded whole.
    Discard(DiscardError),
    /// A release ref was not read or changed.
    Release(ReleaseError),
    /// A proposal ref was not changed.
    Proposal(ProposalError),
    /// A changeset, a page of changesets, a folder or a changeset's difference was not read.
    Changesets(ChangesetsError),
}

/// Why a changeset, a page of changesets, a folder or a changeset's difference could not be read.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ChangesetsError {
    /// The changeset log failed, or holds no such changeset.
    Log(ChangesetLogError),
    /// Derived data failed, or holds no tree for the changeset.
    Derived(DerivedDataError),
}

impl fmt::Display for ChangesetsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Log(error) => write!(f, "{error}"),
            Self::Derived(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ChangesetsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Log(error) => Some(error),
            Self::Derived(error) => Some(error),
        }
    }
}

impl From<ChangesetLogError> for SourceControlError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Changesets(ChangesetsError::Log(error))
    }
}

impl From<DerivedDataError> for SourceControlError {
    fn from(error: DerivedDataError) -> Self {
        Self::Changesets(ChangesetsError::Derived(error))
    }
}

/// Which part of a discard failed, beyond the draft itself.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum DiscardError {
    /// The workspace's runs could not be read or cancelled; the workspace stays open.
    Runs(JobQueueError),
    /// The workspace closed and its cache refs were not removed.
    CacheRefs(CacheRefsError),
}

impl fmt::Display for DiscardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Runs(error) => write!(f, "{error}"),
            Self::CacheRefs(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for DiscardError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Runs(error) => Some(error),
            Self::CacheRefs(error) => Some(error),
        }
    }
}

impl From<DiscardError> for SourceControlError {
    fn from(error: DiscardError) -> Self {
        Self::Discard(error)
    }
}

impl fmt::Display for SourceControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Access(error) => write!(f, "{error}"),
            Self::Upload(error) => write!(f, "upload failed: {error}"),
            Self::Land(error) => write!(f, "landing failed: {error}"),
            Self::ReadFile(error) => write!(f, "reading failed: {error}"),
            Self::History(error) => write!(f, "history failed: {error}"),
            Self::Blame(error) => write!(f, "blame failed: {error}"),
            Self::Workspace(error) => write!(f, "workspace failed: {error}"),
            Self::ListFiles(error) => write!(f, "listing failed: {error}"),
            Self::Discard(error) => write!(f, "discard failed: {error}"),
            Self::Release(error) => write!(f, "release failed: {error}"),
            Self::Proposal(error) => write!(f, "proposal failed: {error}"),
            Self::Changesets(error) => write!(f, "reading changesets failed: {error}"),
        }
    }
}

impl std::error::Error for SourceControlError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Access(error) => Some(error),
            Self::Upload(error) => Some(error),
            Self::Land(error) => Some(error),
            Self::ReadFile(error) => Some(error),
            Self::History(error) => Some(error),
            Self::Blame(error) => Some(error),
            Self::Workspace(error) => Some(error),
            Self::ListFiles(error) => Some(error),
            Self::Discard(error) => Some(error),
            Self::Release(error) => Some(error),
            Self::Proposal(error) => Some(error),
            Self::Changesets(error) => Some(error),
        }
    }
}

impl From<ReleaseError> for SourceControlError {
    fn from(error: ReleaseError) -> Self {
        Self::Release(error)
    }
}

impl From<ProposalError> for SourceControlError {
    fn from(error: ProposalError) -> Self {
        Self::Proposal(error)
    }
}

impl From<AccessError> for SourceControlError {
    fn from(error: AccessError) -> Self {
        Self::Access(error)
    }
}

impl From<UploadsError> for SourceControlError {
    fn from(error: UploadsError) -> Self {
        Self::Upload(error)
    }
}

impl From<LandError> for SourceControlError {
    fn from(error: LandError) -> Self {
        Self::Land(error)
    }
}

impl From<ReadFileError> for SourceControlError {
    fn from(error: ReadFileError) -> Self {
        Self::ReadFile(error)
    }
}

impl From<BlameError> for SourceControlError {
    fn from(error: BlameError) -> Self {
        Self::Blame(error)
    }
}

impl From<HistoryError> for SourceControlError {
    fn from(error: HistoryError) -> Self {
        Self::History(error)
    }
}

impl From<WorkspaceError> for SourceControlError {
    fn from(error: WorkspaceError) -> Self {
        Self::Workspace(error)
    }
}

impl From<ListFilesError> for SourceControlError {
    fn from(error: ListFilesError) -> Self {
        Self::ListFiles(error)
    }
}

/// What a landing records beyond the draft's changes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Landing {
    /// Why.
    pub message: String,
    /// When, in seconds since 1970-01-01T00:00:00Z.
    pub timestamp: i64,
}

/// What a landing did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Landed {
    /// The landed changeset's identifier.
    pub changeset: Address,
    /// The position of its move among those of `main` (ADR 0115).
    pub position: u64,
    /// The number of its change.
    pub change: u64,
    /// The version of the change that landed.
    pub version: u64,
    /// The id of the attempt that landed it.
    pub attempt: Id,
    /// What of the workspace landed; none for a revert, which has none.
    pub workspace: Option<LandedWorkspace>,
}

/// What of a workspace landed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LandedWorkspace {
    /// Which opening of the workspace.
    pub instance: u64,
    /// The version of it that landed, though more may have been recorded since.
    pub version: u64,
}

/// Which previous versions a history follows (ADR 0081).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Walk {
    /// Every entry of every version's previous list.
    Every,
    /// The first entry of each version's previous list only.
    FirstPrevious,
}

/// A file's blame.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum FileBlame {
    /// The file is text: where each of its lines came from, in line order.
    Lines(Vec<BlameLine>),
    /// The file is not text, and has no blame.
    Binary,
}

/// The changeset that introduced a line.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct BlameLine {
    /// The changeset.
    pub changeset: Address,
    /// Its author.
    pub author: String,
    /// Its timestamp, in seconds since 1970-01-01T00:00:00Z.
    pub timestamp: i64,
}

/// One version of a file: what the changeset that introduced it did to the path, and why it
/// landed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Version {
    /// The changeset that introduced this version.
    pub changeset: Address,
    /// The path the file is at.
    pub path: Path,
    /// The file.
    pub file: File,
    /// The nodes of the same path in the parent changesets, in parent order; empty where no
    /// parent has the path.
    pub previous: Vec<Address>,
    /// The changeset's author.
    pub author: String,
    /// The changeset's timestamp, in seconds since 1970-01-01T00:00:00Z.
    pub timestamp: i64,
    /// The changeset's landing message.
    pub message: String,
}

/// A file as `main` holds it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FileContent {
    /// The file's mode.
    pub kind: FileKind,
    /// Whether the file is stored as chunks (ADR 0082).
    pub chunked: bool,
    /// A grant to download the file's bytes; its chunk list's where it is chunked.
    pub download: Grant,
    /// The chunks of a chunked file, in file order; empty for a file stored whole.
    pub chunks: Vec<ChunkDownload>,
}

/// Why a path conflicts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PathConflict {
    /// The two sides' versions of the file do not merge.
    File(FileConflict),
    /// The path holds a file where the other side has a directory, or lies under one.
    FileAgainstDirectory,
    /// The path is a check file the merge makes define a check that none of the trees it merges
    /// defined, so that no landing judged it (ADR 0112); only a revert is refused for it.
    UnjudgedCheck,
}

/// Why a draft did not land.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum LandError {
    /// Paths conflict with what `main` changed since the draft's base; each with its reason.
    Conflicts(BTreeMap<Path, PathConflict>),
    /// The same, and at least one of the paths is one the caller may not read; carries the others.
    UnreadableConflicts(BTreeMap<Path, PathConflict>),
    /// `main` moved between the landing's read and its compare-and-swap; the landing was not
    /// applied.
    MainMoved {
        /// Where `main` points.
        current: Option<Address>,
    },
    /// Something else the landing was judged on, the permissions it uses among them, kept changing
    /// before `main` was moved; the landing was not applied.
    Changed,
    /// The store's hold on the commit had ended before `main` was moved (ADR 0113); the landing
    /// was not applied.
    Expired,
    /// Whether the landing was applied is not known: the connection broke as `main` was moved, or
    /// the caller of an attempt asked again could not be judged.
    /// Asked again with `attempt` it is.
    Unknown {
        /// The id of the attempt.
        attempt: Id,
    },
    /// An outside does not answer for every path before its first answers are too old to land by
    /// (ADR 0117); the landing was not applied.
    AnswersTooOld,
    /// The attempt id was used for something else.
    AttemptReused,
    /// The draft changes no path, so there is nothing to judge and `main` does not move.
    NothingChanged,
    /// The draft's changes are on `main` already, made since its base, so `main` does not move.
    AlreadyOnMain,
    /// The draft's base is not `main` or a first-parent ancestor of it.
    BaseNotOnMain,
    /// The draft's tree could not be derived.
    Tree(DerivationError<DeriveError>),
    /// The object store failed.
    Objects(ObjectStoreError),
    /// What the store keeps of a repository's content could not be read or written.
    Holds(ContentHoldsError),
    /// The changeset log failed.
    Log(ChangesetLogError),
    /// Derived data failed.
    Derived(DerivedDataError),
    /// The draft store failed.
    Drafts(DraftStoreError),
    /// The landed changeset has no encoding.
    Encode(EncodeError),
    /// The ledger failed.
    Ledger(LedgerError),
    /// No random bytes were to be had.
    Entropy,
    /// The caller may not land the draft.
    Access(AccessError),
    /// The draft landed and `main` advanced to `landed`, but its checks were not queued; carries
    /// why. The landing is not undone.
    ChecksNotQueued {
        /// The changeset that landed.
        landed: Address,
        /// Why queuing its checks failed.
        cause: String,
    },
    /// The draft landed and its checks were queued, but its workspace cache refs were not
    /// removed. The landing is not undone.
    CacheRefs(CacheRefsError),
}

impl fmt::Display for LandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflicts(paths) => write!(f, "{} conflicting paths", paths.len()),
            Self::UnreadableConflicts(_) => {
                write!(f, "conflicts on a path the caller may not read")
            }
            Self::MainMoved {
                current: Some(current),
            } => write!(f, "main moved to {current}"),
            Self::MainMoved { current: None } => write!(f, "main was unset"),
            Self::Changed => write!(f, "what the landing was judged on changed"),
            Self::Expired => write!(f, "the store's hold on the commit had ended"),
            Self::Unknown { attempt } => {
                write!(f, "the outcome of the attempt {attempt} is not known")
            }
            Self::AnswersTooOld => write!(
                f,
                "the answers that allow the landing grow too old before it is made"
            ),
            Self::AttemptReused => write!(f, "the attempt id was used for something else"),
            Self::NothingChanged => write!(f, "the draft changes nothing"),
            Self::AlreadyOnMain => write!(f, "main already has these changes"),
            Self::BaseNotOnMain => write!(f, "the draft's base is not on main"),
            Self::Tree(error) => write!(f, "{error}"),
            Self::Objects(error) => write!(f, "{error}"),
            Self::Holds(error) => write!(f, "{error}"),
            Self::Log(error) => write!(f, "{error}"),
            Self::Derived(error) => write!(f, "{error}"),
            Self::Drafts(error) => write!(f, "{error}"),
            Self::Encode(error) => write!(f, "{error}"),
            Self::Ledger(error) => write!(f, "{error}"),
            Self::Entropy => write!(f, "no random bytes were to be had"),
            Self::Access(error) => write!(f, "{error}"),
            Self::ChecksNotQueued { landed, cause } => write!(
                f,
                "changeset {landed} landed and its checks were not queued: {cause}"
            ),
            Self::CacheRefs(error) => write!(f, "landed, but the cache refs stay: {error}"),
        }
    }
}

impl std::error::Error for LandError {}

impl From<ObjectStoreError> for LandError {
    fn from(error: ObjectStoreError) -> Self {
        Self::Objects(error)
    }
}

impl From<ContentHoldsError> for LandError {
    fn from(error: ContentHoldsError) -> Self {
        Self::Holds(error)
    }
}

impl From<CacheRefsError> for LandError {
    fn from(error: CacheRefsError) -> Self {
        Self::CacheRefs(error)
    }
}

impl From<ChangesetLogError> for LandError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}

impl From<DerivedDataError> for LandError {
    fn from(error: DerivedDataError) -> Self {
        Self::Derived(error)
    }
}

impl From<DraftStoreError> for LandError {
    fn from(error: DraftStoreError) -> Self {
        Self::Drafts(error)
    }
}

impl From<AccessError> for LandError {
    fn from(error: AccessError) -> Self {
        Self::Access(error)
    }
}

impl From<LedgerError> for LandError {
    fn from(error: LedgerError) -> Self {
        if matches!(error, LedgerError::AttemptReused) {
            Self::AttemptReused
        } else {
            Self::Ledger(error)
        }
    }
}

/// A number or an id the ledger does not take.
impl From<FieldError> for LandError {
    fn from(error: FieldError) -> Self {
        Self::Ledger(LedgerError::Backend(error.to_string()))
    }
}

impl From<EncodeError> for LandError {
    fn from(error: EncodeError) -> Self {
        Self::Encode(error)
    }
}

/// Why a file could not be read.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ReadFileError {
    /// The changeset read, `main`'s unless another was named, holds no file at the path.
    NotFound(Path),
    /// The object store failed.
    Objects(ObjectStoreError),
    /// The changeset log failed.
    Log(ChangesetLogError),
    /// Derived data failed.
    Derived(DerivedDataError),
}

impl fmt::Display for ReadFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(path) => write!(f, "there is no file {path}"),
            Self::Objects(error) => write!(f, "{error}"),
            Self::Log(error) => write!(f, "{error}"),
            Self::Derived(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ReadFileError {}

impl From<ObjectStoreError> for ReadFileError {
    fn from(error: ObjectStoreError) -> Self {
        Self::Objects(error)
    }
}

impl From<ChangesetLogError> for ReadFileError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}

impl From<DerivedDataError> for ReadFileError {
    fn from(error: DerivedDataError) -> Self {
        Self::Derived(error)
    }
}

/// Why a history could not be read.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum HistoryError {
    /// A changeset's file-version nodes could not be derived.
    FileVersions(DerivationError<FileVersionError>),
    /// The changeset log failed.
    Log(ChangesetLogError),
    /// Derived data failed.
    Derived(DerivedDataError),
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FileVersions(error) => write!(f, "{error}"),
            Self::Log(error) => write!(f, "{error}"),
            Self::Derived(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for HistoryError {}

impl From<DerivationError<FileVersionError>> for HistoryError {
    fn from(error: DerivationError<FileVersionError>) -> Self {
        Self::FileVersions(error)
    }
}

impl From<ChangesetLogError> for HistoryError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}

impl From<DerivedDataError> for HistoryError {
    fn from(error: DerivedDataError) -> Self {
        Self::Derived(error)
    }
}

/// A workspace as the caller sees it: a draft with its base, its description and its changes
/// against the base.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Workspace {
    /// The opening of the draft this is; landing closes it (ADR 0051).
    pub instance: Instance,
    /// 0 when the workspace opens, and one more each time its changes are recorded.
    pub version: u64,
    /// The changeset the workspace was opened on; `None` where `main` was unset.
    pub base: Option<Address>,
    /// What the work is for; empty until set.
    pub description: String,
    /// When the workspace was opened, last recorded into or last described, in seconds since
    /// 1970-01-01T00:00:00Z.
    pub recorded_at: i64,
    /// When the workspace expires unless recorded into before; `None` where expiry is off
    /// (ADR 0075).
    pub expires_at: Option<i64>,
    /// The paths the workspace changes, in path order. A path whose change leaves the base's file
    /// as it is is not listed.
    pub changes: Vec<ChangedPath>,
    /// The party that opened the workspace for its principal, a bot for a bot's token; `None`
    /// where the principal opened it itself (ADR 0101).
    pub actor: Option<Actor>,
}

/// One path a workspace changes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ChangedPath {
    /// The path.
    pub path: Path,
    /// What the workspace does to the path against the base.
    pub status: ChangeStatus,
    /// The file's mode: the workspace's for an added or modified path, the base's for a deleted
    /// one.
    pub kind: FileKind,
    /// Whether the file `kind` describes is stored as chunks.
    pub chunked: bool,
    /// The address of the workspace's content; none for a deleted path.
    pub content: Option<Address>,
    /// A grant to download the workspace's content, the chunk list of a chunked file; none for
    /// a deleted path.
    pub download: Option<Grant>,
    /// The chunks of a chunked file, in file order.
    pub chunks: Vec<ChunkDownload>,
}

/// The difference of one changed path from the base to the workspace.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PathDiff {
    /// The path.
    pub path: Path,
    /// What the workspace does to the path against the base.
    pub status: ChangeStatus,
    /// How the content differs.
    pub diff: ContentDiff,
    /// The change of file kind, where the path is on both sides and its kind differs, whatever
    /// the content does.
    pub kind_change: Option<KindChange>,
}

/// The most files a changeset's difference answers with their difference; beyond them only the
/// counts are answered.
pub const MAX_DIFF_FILES: usize = 300;

/// The most bytes of unified difference a changeset's difference answers; beyond them only the
/// counts are answered.
pub const MAX_DIFF_BYTES: usize = 1 << 20;

/// What a changeset changed against the changeset it is compared with.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ChangesetDiff {
    /// The changeset compared with; `None` for nothing, before a first changeset.
    pub base: Option<Address>,
    /// Each file that differs, in path order.
    pub files: Vec<FileDiff>,
}

/// How one file differs between two changesets.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FileDiff {
    /// The path.
    pub path: Path,
    /// What the later changeset does to the path against the earlier.
    pub status: ChangeStatus,
    /// How the content differs; `None` where it was left out for the size of the whole.
    pub diff: Option<ContentDiff>,
    /// The change of file kind, where the path is on both sides and its kind differs; `None` also
    /// where no content was read, for the number of files.
    pub kind_change: Option<KindChange>,
    /// The lines added and removed; `None` where a side is not text, or where no content was read,
    /// for the number of files.
    pub lines: Option<LineCounts>,
}

/// How many lines a file's difference adds and removes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LineCounts {
    /// The lines added.
    pub added: u64,
    /// The lines removed.
    pub removed: u64,
}

impl LineCounts {
    /// The counts of `diff`; `None` where a side is not text.
    #[must_use]
    pub fn of(diff: &ContentDiff) -> Option<Self> {
        match diff {
            ContentDiff::Lines(unified) => {
                let mut counts = Self {
                    added: 0,
                    removed: 0,
                };
                // The first two lines name the sides.
                for line in unified.lines().skip(2) {
                    if line.starts_with('+') {
                        counts.added += 1;
                    } else if line.starts_with('-') {
                        counts.removed += 1;
                    }
                }
                Some(counts)
            }
            ContentDiff::KindOnly => Some(Self {
                added: 0,
                removed: 0,
            }),
            ContentDiff::Binary => None,
        }
    }
}

/// A file of a changeset's tree.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ListedFile {
    /// The file's path.
    pub path: Path,
    /// The file's mode.
    pub kind: FileKind,
    /// Whether the file is stored as chunks.
    pub chunked: bool,
    /// The content's address; a chunked file's chunk list's.
    pub content: Address,
    /// A grant to download the object at `content`.
    pub download: Grant,
    /// The chunks of a chunked file, in file order.
    pub chunks: Vec<ChunkDownload>,
}

/// Why a workspace could not be read or changed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum WorkspaceError {
    /// The draft neither holds the content with this address nor reads it at the path, or the
    /// store holds no object with it; the two are answered alike (ADR 0113).
    ObjectMissing(Address),
    /// The content with this address may not be recorded as the change says.
    FileRefused(Address, FileRefusal),
    /// The object store failed.
    Objects(ObjectStoreError),
    /// The changeset log failed.
    Log(ChangesetLogError),
    /// Derived data failed.
    Derived(DerivedDataError),
    /// The draft store failed, or holds no such workspace.
    Drafts(DraftStoreError),
    /// A write's preconditions did not hold at the draft's version (ADR 0103); names each path
    /// whose precondition failed. Nothing was recorded.
    PreconditionsFailed(BTreeSet<Path>),
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ObjectMissing(address) => write!(
                f,
                "object {address} was not uploaded and accepted for this draft"
            ),
            Self::FileRefused(address, refusal) => write!(f, "object {address}: {refusal}"),
            Self::PreconditionsFailed(paths) => {
                write!(f, "the preconditions on {} paths do not hold", paths.len())
            }
            Self::Objects(error) => write!(f, "{error}"),
            Self::Log(error) => write!(f, "{error}"),
            Self::Derived(error) => write!(f, "{error}"),
            Self::Drafts(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for WorkspaceError {}

impl From<ObjectStoreError> for WorkspaceError {
    fn from(error: ObjectStoreError) -> Self {
        Self::Objects(error)
    }
}

impl From<ChangesetLogError> for WorkspaceError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}

impl From<DerivedDataError> for WorkspaceError {
    fn from(error: DerivedDataError) -> Self {
        Self::Derived(error)
    }
}

impl From<DraftStoreError> for WorkspaceError {
    fn from(error: DraftStoreError) -> Self {
        Self::Drafts(error)
    }
}

/// Why a changeset's files could not be listed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ListFilesError {
    /// The object store failed.
    Objects(ObjectStoreError),
    /// Derived data failed, or holds no tree for the changeset.
    Derived(DerivedDataError),
}

impl fmt::Display for ListFilesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Objects(error) => write!(f, "{error}"),
            Self::Derived(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ListFilesError {}

impl From<ObjectStoreError> for ListFilesError {
    fn from(error: ObjectStoreError) -> Self {
        Self::Objects(error)
    }
}

impl From<DerivedDataError> for ListFilesError {
    fn from(error: DerivedDataError) -> Self {
        Self::Derived(error)
    }
}

/// Why a blame could not be read.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum BlameError {
    /// The changeset holds no file at the path.
    NotFound(Path),
    /// The versions of the path could not be derived.
    History(HistoryError),
    /// The object store failed.
    Objects(ObjectStoreError),
    /// The changeset log failed.
    Log(ChangesetLogError),
    /// Derived data failed.
    Derived(DerivedDataError),
}

impl fmt::Display for BlameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(path) => write!(f, "the changeset holds no file {path}"),
            Self::History(error) => write!(f, "{error}"),
            Self::Objects(error) => write!(f, "{error}"),
            Self::Log(error) => write!(f, "{error}"),
            Self::Derived(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for BlameError {}

impl From<HistoryError> for BlameError {
    fn from(error: HistoryError) -> Self {
        Self::History(error)
    }
}

impl From<ObjectStoreError> for BlameError {
    fn from(error: ObjectStoreError) -> Self {
        Self::Objects(error)
    }
}

impl From<ChangesetLogError> for BlameError {
    fn from(error: ChangesetLogError) -> Self {
        Self::Log(error)
    }
}

impl From<DerivedDataError> for BlameError {
    fn from(error: DerivedDataError) -> Self {
        Self::Derived(error)
    }
}
