//! The source-control driving port, served by the upload, staging, workspace, landing, reading and
//! history use cases over the driven ports it is given. Each operation first checks, through the
//! authorisation decision, that the caller may do what it asks.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::{self, Future};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use futures_util::stream::{self, StreamExt, TryStreamExt};
use ledger::domain::body::{self, Permissions, Question, Used};
use ledger::domain::field::{FieldError, Id, Text, Time};
use ledger::domain::landing::Grounds;
use ledger::domain::who::{self, Who};
use ledger::port::driven::landings::Landings;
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
    Action, AuthorisationDecision, OUTSIDE_LIMIT, Resource,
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
    ChangesetDiff, DiscardError, FileBlame, FileContent, FileDiff, LandError, Landed, Landing,
    LineCounts, ListFilesError, ListedFile, MAX_DIFF_BYTES, MAX_DIFF_FILES, PathConflict, PathDiff,
    ProposalError, ProposalPage, ProposalSummary, Refs, ReleaseChange, ReleaseError, SourceControl,
    SourceControlError, Version, Walk, Workspace, WorkspaceError,
};
use crate::use_case::checks::tree_checks::{definitions_by_folder, tree_files};
use crate::use_case::checks::visibility::Reader;
use crate::use_case::discarding_objects::DiscardingObjects;
use crate::use_case::environment::Pause;
use crate::use_case::index::blame::file_blame;
use crate::use_case::index::browsing::{
    ChangedFile, Readable, changed_files, changeset_info, changesets, folder as folder_entries,
};
use crate::use_case::index::history::history;
use crate::use_case::index::list_files::files_under;
use crate::use_case::index::read_file::read_file;
use crate::use_case::ledger::land::{
    self, Allowed, LandingJudge, LandingPorts, Request, WholeFiles, derive_trees_knowing, rebase,
};
use crate::use_case::ledger::landing_attempts::LandingAttempts;
use crate::use_case::ledger::landing_gates::LandingGates;
use crate::use_case::ledger::proposal_refs::Proposing;
use crate::use_case::ledger::release_refs::Releasing;
use crate::use_case::organisation::relay::within;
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
    /// Records each landing and moves `main` with it.
    pub landings: Arc<dyn Landings>,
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

/// What allows a caller to write what its landing changes.
struct Writing<'a> {
    authorisation: &'a dyn AuthorisationDecision,
    directory: &'a dyn RepositoryDirectory,
    caller: &'a Caller,
    organisation: &'a OrganisationName,
    name: &'a RepositoryName,
    repository: RepositoryId,
    /// The principal as the ledger names it.
    principal: Id,
    /// How long an outside's answer is used, from when it was asked.
    limit: Duration,
    /// How the wait for them is ended.
    pause: Pause,
    answers: Mutex<Answers>,
}

/// What an outside answered for one landing.
#[derive(Default)]
struct Answers {
    /// The paths it allowed, each with when that was asked.
    allowed: BTreeMap<Path, Answer>,
    /// How long it took over the last it was asked.
    asking: Duration,
}

/// When an outside was asked about a path it allowed.
#[derive(Clone, Copy)]
struct Answer {
    asked: Instant,
    /// Whether it was asked again as the landing held the gate, which it is once.
    again: bool,
}

/// How many paths an outside is asked about at once, as one question where it takes many.
const ASKED_TOGETHER: usize = 16;

/// How many such questions of one landing wait for their answers at once.
const QUESTIONS_AT_ONCE: usize = 8;

impl Writing<'_> {
    fn answers(&self) -> MutexGuard<'_, Answers> {
        self.answers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn require(&self, paths: &[&Path]) -> Result<(), AccessError> {
        require_paths(
            self.authorisation,
            self.caller,
            self.organisation,
            self.name,
            self.repository,
            Access::Write,
            paths.iter().copied(),
        )
        .await
    }

    /// The answers of `asking`, unless they take as long as an answer is used: the first would be
    /// too old by then, and whoever waits for the gate would wait on.
    async fn in_time(
        &self,
        paths: usize,
        asking: impl Future<Output = Result<(), LandError>>,
    ) -> Result<(), LandError> {
        let started = Instant::now();
        let answered = within(asking, (self.pause)(self.limit)).await;
        self.answers().asking = started.elapsed();
        answered.unwrap_or_else(|| Err(self.too_old(paths, started)))
    }

    /// Asks whether the caller may write each of `paths`. An outside is asked a few at a time and
    /// side by side, and when is kept of each it allows; `again` says that the landing holds the
    /// gate.
    ///
    /// # Errors
    ///
    /// [`AccessError::PathsDenied`] naming every path denied, and the outside's failure.
    async fn ask(&self, paths: &[&Path], again: bool) -> Result<(), LandError> {
        if paths.is_empty() || self.authorisation.decides_by_grants() {
            return Ok(self.require(paths).await?);
        }
        let questions: Vec<_> = paths
            .chunks(ASKED_TOGETHER)
            .map(|together| async move {
                let asked = Instant::now();
                match self.require(together).await {
                    Ok(()) => Ok((asked, together, BTreeSet::new())),
                    Err(AccessError::PathsDenied { paths, .. }) => Ok((asked, together, paths)),
                    Err(error) => Err(error),
                }
            })
            .collect();
        let answered: Vec<_> = stream::iter(questions)
            .buffer_unordered(QUESTIONS_AT_ONCE)
            .try_collect()
            .await?;
        let mut denied = BTreeSet::new();
        let mut answers = self.answers();
        for (asked, together, refused) in answered {
            answers.allowed.extend(
                together
                    .iter()
                    .filter(|path| !refused.contains(**path))
                    .map(|path| ((*path).clone(), Answer { asked, again })),
            );
            denied.extend(refused);
        }
        drop(answers);
        if denied.is_empty() {
            Ok(())
        } else {
            Err(AccessError::PathsDenied {
                access: Access::Write,
                paths: denied,
            }
            .into())
        }
    }

    /// Whether the caller may read each of `paths`. Codehub's own grants let whoever writes a
    /// path read it, so nothing is asked of them; an outside is asked as it is about writing, a
    /// few paths at a time and side by side, so that reading takes it no longer than writing.
    ///
    /// # Errors
    ///
    /// The outside's failure.
    async fn reads_all(&self, paths: &[&Path]) -> Result<bool, LandError> {
        if self.authorisation.decides_by_grants() {
            return Ok(true);
        }
        let questions: Vec<_> = paths
            .chunks(ASKED_TOGETHER)
            .map(|together| async move {
                let read = require_paths(
                    self.authorisation,
                    self.caller,
                    self.organisation,
                    self.name,
                    self.repository,
                    Access::Read,
                    together.iter().copied(),
                )
                .await;
                match read {
                    Ok(()) => Ok(true),
                    // A token that does not delegate reading is one more that may not read.
                    Err(AccessError::PathsDenied { .. } | AccessError::Denied(_)) => Ok(false),
                    Err(error) => Err(error),
                }
            })
            .collect();
        let answered: Vec<bool> = stream::iter(questions)
            .buffer_unordered(QUESTIONS_AT_ONCE)
            .try_collect()
            .await?;
        Ok(answered.into_iter().all(|read| read))
    }

    /// The refusal of a landing of `paths` paths whose answers, the first of them asked at `first`,
    /// do not stay good until it is made, told to the operator, who alone can change that.
    fn too_old(&self, paths: usize, first: Instant) -> LandError {
        let age = first.elapsed();
        let asking = self.answers().asking;
        tracing::warn!(
            paths,
            limit_seconds = self.limit.as_secs_f64(),
            age_seconds = age.as_secs_f64(),
            asking_seconds = asking.as_secs_f64(),
            "a landing is refused, since the answers that allow it grow too old before it is made: \
             {}",
            what_to_change(age, asking)
        );
        LandError::AnswersTooOld
    }

    /// Asks again about those of `paths` whose answers would not last until the commit is written:
    /// the ones older than half the limit, each once, so that the landing holds the gate no longer
    /// than one round of asking takes.
    async fn renew(&self, paths: &BTreeSet<&Path>) -> Result<(), LandError> {
        loop {
            let old: Vec<&Path> = {
                let answers = self.answers();
                let old = |path: &&Path| {
                    answers.allowed.get(*path).is_none_or(|answer| {
                        !answer.again && answer.asked.elapsed() >= self.limit / 2
                    })
                };
                paths.iter().copied().filter(old).collect()
            };
            if old.is_empty() {
                return Ok(());
            }
            self.ask(&old, true).await?;
        }
    }

    /// What allows the caller to write `paths`: codehub's own grants as `grounds`, read by `read`,
    /// hold them, or the answers of an outside.
    async fn allow(
        &self,
        grounds: &Grounds,
        read: Instant,
        paths: &BTreeSet<&Path>,
    ) -> Result<Allowed, LandError> {
        if self.authorisation.decides_by_grants() {
            let written: Vec<Vec<u8>> = paths.iter().map(|path| path.to_bytes()).collect();
            let used = grounds
                .held
                .writing(self.principal, written.iter().map(Vec::as_slice))
                .map_err(|denied| AccessError::PathsDenied {
                    access: Access::Write,
                    paths: paths
                        .iter()
                        .filter(|path| denied.contains(&Text::new(path.to_bytes())))
                        .map(|path| (*path).clone())
                        .collect(),
                })?;
            return Ok(Allowed {
                used,
                answers_until: None,
            });
        }
        self.in_time(paths.len(), self.renew(paths)).await?;
        let answers = self.answers().allowed.clone();
        let first = answers.values().map(|answer| answer.asked).min();
        if let Some(first) = first.filter(|first| first.elapsed() >= self.limit) {
            return Err(self.too_old(paths.len(), first));
        }
        let resource = body::Resource {
            kind: Text::from("repository"),
            id: Text::from(format!("{}/{}", self.organisation, self.name).as_str()),
        };
        let mut oldest = None;
        let mut questions = BTreeSet::new();
        for (path, answer) in answers.iter().filter(|(path, _)| paths.contains(*path)) {
            let asked_at = in_the_databases_time(grounds.now, read, answer.asked)?;
            oldest = Some(oldest.map_or(asked_at, |oldest: Time| oldest.min(asked_at)));
            questions.insert(Question {
                principal: self.principal,
                actor: actor(self.caller),
                action: Text::from("write"),
                resource: Some(resource.clone()),
                path: Some(Text::new(path.to_bytes())),
                allowed: true,
                asked_at,
            });
        }
        let limit = i64::try_from(self.limit.as_micros()).unwrap_or(i64::MAX);
        let answers_until = oldest
            .map(|oldest| Time::from_unix_micros(oldest.unix_micros().saturating_add(limit)))
            .transpose()?;
        Ok(Allowed {
            used: Used {
                paths: paths
                    .iter()
                    .map(|path| Text::new(path.to_bytes()))
                    .collect(),
                permissions: Permissions::Questions(questions),
            },
            answers_until,
        })
    }

    /// Refuses where the repository is no longer there. Otherwise the ledger found the oldest
    /// answers of an outside too old, so those are forgotten and asked for again, and where that
    /// was done already the landing is refused.
    async fn forget(&self) -> Result<(), LandError> {
        let here = self.directory.names_of(self.repository).await;
        if here.map_err(AccessError::from)?.is_none() {
            return Err(AccessError::RepositoryNotFound(self.repository).into());
        }
        let mut answers = self.answers();
        let Some(oldest) = answers
            .allowed
            .values()
            .min_by_key(|answer| answer.asked)
            .copied()
        else {
            return Ok(());
        };
        if oldest.again {
            let paths = answers.allowed.len();
            drop(answers);
            return Err(self.too_old(paths, oldest.asked));
        }
        answers
            .allowed
            .retain(|_, answer| answer.asked != oldest.asked);
        Ok(())
    }
}

/// What an operator changes where the answers a landing rests on are `age` old, of which asking
/// the outside took `asking`.
fn what_to_change(age: Duration, asking: Duration) -> &'static str {
    if asking >= age / 2 {
        "asking the decision point takes most of the time; raise \
         CODEHUB_AUTHZEN_ANSWER_LIMIT_SECONDS, or set CODEHUB_AUTHZEN_EVALUATIONS where it takes \
         many questions in one request"
    } else {
        "reading and writing the landing's files takes most of the time, and not the decision \
         point; look at the object store and the database, or raise \
         CODEHUB_AUTHZEN_ANSWER_LIMIT_SECONDS"
    }
}

/// `at` in the database's time, by which the ledger holds the limit, where the database said it was
/// `now` in an answer that had come by `read`. Never later than it was, since the database read its
/// clock before its answer came.
fn in_the_databases_time(now: Time, read: Instant, at: Instant) -> Result<Time, FieldError> {
    let micros = |elapsed: Duration| i64::try_from(elapsed.as_micros()).unwrap_or(i64::MAX);
    let now = now.unix_micros();
    Time::from_unix_micros(match read.checked_duration_since(at) {
        // One more, for the part of a microsecond that is cut off.
        Some(before) => now.saturating_sub(micros(before)).saturating_sub(1),
        None => now.saturating_add(micros(at.saturating_duration_since(read))),
    })
}

/// The party acting for `caller`, as the ledger names it.
fn actor(caller: &Caller) -> Option<who::Actor> {
    caller.actor().map(|actor| who::Actor {
        issuer: Text::from(actor.issuer()),
        subject: Text::from(actor.subject()),
    })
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
    writing: Writing<'a>,
    /// Whether the caller may read every path of the draft.
    reads_all: bool,
}

impl LandingJudge for ChangedCheckScopes<'_> {
    async fn allow(
        &self,
        grounds: &Grounds,
        read: Instant,
        paths: &BTreeSet<&Path>,
    ) -> Result<Allowed, LandError> {
        self.writing.allow(grounds, read, paths).await
    }

    async fn forget(&self) -> Result<(), LandError> {
        self.writing.forget().await
    }

    fn tells_unchanged(&self) -> bool {
        self.reads_all
    }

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
    landings: Arc<dyn Landings>,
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
    /// How long an outside's answer is used for a landing, from when it was asked.
    outside_limit: Duration,
    /// How the wait for its answers is ended at that limit.
    pause: Pause,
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
            landings,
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
            landings,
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
            outside_limit: OUTSIDE_LIMIT,
            pause: |_| Box::pin(future::pending()),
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

    /// This source control landing by no answer of an outside asked longer than `limit` ago (ADR
    /// 0117), and waiting no longer than that, by `pause`, for its answers. Until this is called
    /// the limit is [`OUTSIDE_LIMIT`], and the wait has none.
    #[must_use]
    pub fn with_outside_limit(self, limit: Duration, pause: Pause) -> Self {
        Self {
            outside_limit: limit,
            pause,
            ..self
        }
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
            landings,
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
            outside_limit,
            pause,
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
            landings,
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
            outside_limit,
            pause,
            idle_expiry,
            proposers_draft,
            after_landing,
            gates,
        }
    }
}

impl<P> SourceControlService<P> {
    /// The paths among `changes`, which `reader` may read, that landing them on `main` as it is
    /// now would refuse as conflicting. A file both sides changed is merged to find it, and the
    /// merge is not stored.
    async fn conflicts_with(
        &self,
        reader: &Reader<'_>,
        repository: RepositoryId,
        base: Option<Address>,
        main: Option<Address>,
        changes: BTreeMap<Path, Change>,
    ) -> Result<Vec<Path>, SourceControlError> {
        let objects = DiscardingObjects::over(Arc::clone(&self.objects));
        let rebased = rebase(
            &objects,
            &*self.log,
            &*self.derived,
            repository,
            base,
            main,
            changes,
        )
        .await;
        let found = match rebased {
            Ok(rebased) => {
                self.path_conflicts(repository, main, rebased.changes)
                    .await?
            }
            Err(LandError::Conflicts(conflicts)) => conflicts,
            Err(error) => return Err(error.into()),
        };
        if found.is_empty() {
            return Ok(Vec::new());
        }
        let shown = reader.conflicts(found).await?;
        Ok(
            if let LandError::Conflicts(shown) | LandError::UnreadableConflicts(shown) = shown {
                shown.into_keys().collect()
            } else {
                Vec::new()
            },
        )
    }

    /// Every place where `changes` leave a file where `main` has a folder, or the reverse. These
    /// are found only as the trees are derived, one at a time in name order, so the changes at and
    /// under each one found are dropped and the rest derived again. What is found under a path the
    /// caller may read therefore never depends on what else `main` holds (ADR 0112). Each round
    /// drops a change, so there are no more rounds than changes.
    async fn path_conflicts(
        &self,
        repository: RepositoryId,
        main: Option<Address>,
        changes: BTreeMap<Path, Change>,
    ) -> Result<BTreeMap<Path, PathConflict>, SourceControlError> {
        let mut landing = Changeset {
            parents: main.into_iter().collect(),
            author: String::new(),
            timestamp: 0,
            message: String::new(),
            changes,
        };
        let mut known = BTreeMap::new();
        let mut found = BTreeMap::new();
        loop {
            match derive_trees_knowing(&*self.derived, repository, &landing, &mut known).await {
                Ok(_) => return Ok(found),
                Err(LandError::Conflicts(conflicts)) => {
                    let left = landing.changes.len();
                    for path in conflicts.keys() {
                        let under = Prefix::from(path.clone());
                        landing.changes.retain(|changed, _| !under.covers(changed));
                    }
                    found.extend(conflicts);
                    if landing.changes.len() == left {
                        return Ok(found);
                    }
                }
                Err(error) => return Err(error.into()),
            }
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

    /// What the attempt of `request` did, where it landed the workspace `request` names. Which
    /// opening of the name that was is not asked: there is none now to tell it from.
    async fn landed_before(&self, request: &Request<'_>) -> Result<Option<Landed>, LandError> {
        let Some(landed) = request.grounds(&*self.landings).await?.landed else {
            return Ok(None);
        };
        let name = request.draft.map(|name| Text::from(name.as_str()));
        if landed.work.draft.as_ref().map(|draft| &draft.name) != name.as_ref() {
            return Err(LandError::AttemptReused);
        }
        Ok(Some(land::landed(&landed, request.attempt)?))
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
        attempt: Option<Id>,
    ) -> Result<Landed, SourceControlError> {
        let (organisation, name) = match (self.names(caller, repository).await, attempt) {
            // Whether the attempt landed before may not be told to a caller nobody could judge.
            (Err(AccessError::Authorisation(error)), Some(attempt)) => {
                tracing::warn!(%error, "who asks after a landing could not be judged");
                return Err(LandError::Unknown { attempt }.into());
            }
            (names, _) => names?,
        };
        let principal = land::principal(caller.principal().id())?;
        let request = Request {
            repository,
            organisation: &organisation,
            who: Who {
                actor: actor(caller),
                ..Who::principal(principal)
            },
            author: caller.author().to_string(),
            attempt: match attempt {
                Some(attempt) => attempt,
                None => land::new_attempt(landing.timestamp)?,
            },
            draft: Some(draft),
            undoes: None,
        };
        let id = draft_id(caller, draft);
        let staged = match self.drafts.get(repository, &id).await {
            Ok(staged) => staged,
            Err(error) => {
                // A landing closes its draft, so one asked about again may have none.
                let missing = matches!(error, DraftStoreError::NotFound(_));
                let landed = if missing && attempt.is_some() {
                    self.landed_before(&request).await?
                } else {
                    None
                };
                return landed.ok_or_else(|| LandError::from(error).into());
            }
        };
        let writing = Writing {
            authorisation: &*self.authorisation,
            directory: &*self.directory,
            caller,
            organisation: &organisation,
            name: &name,
            repository,
            principal,
            limit: self.outside_limit,
            pause: self.pause,
            answers: Mutex::default(),
        };
        // Of a draft that changes nothing this asks no path, so it is refused for that and not
        // for want of a permission.
        let paths: Vec<&Path> = staged.changes.keys().collect();
        // Reading is asked beside writing, of every draft, so that whether it is asked, how long
        // it takes and whether it fails say nothing of what `main` holds.
        let mut reads_all = false;
        let asking = async {
            let (written, read) =
                futures_util::future::join(writing.ask(&paths, false), writing.reads_all(&paths))
                    .await;
            written?;
            reads_all = read?;
            Ok(())
        };
        let refused = match writing.in_time(paths.len(), asking).await {
            Err(error) => Some(error),
            Ok(()) if paths.is_empty() => Some(LandError::NothingChanged),
            Ok(()) => None,
        };
        if let Some(error) = refused {
            // What landed before is no less so for what the caller may no longer do, nor for the
            // draft opened under the name since.
            let landed = if attempt.is_some() {
                self.landed_before(&request).await?
            } else {
                None
            };
            return landed.ok_or_else(|| error.into());
        }
        let landing = if landing.message.is_empty() {
            Landing {
                message: staged.description.clone(),
                ..landing
            }
        } else {
            landing
        };
        let ports = LandingPorts {
            objects: &*self.objects,
            holds: &*self.holds,
            log: &*self.log,
            derived: &*self.derived,
            commits: &*self.commits,
            landings: &*self.landings,
        };
        // A large file whose SHA-256 nothing kept is read for the digest of the edits before the
        // gate, so that no other landing waits for it.
        let whole = WholeFiles::default();
        whole
            .read_ahead(ports, repository, staged.base, &staged.changes)
            .await?;
        // The gate covers the attempts at the move alone (ADR 0039). The draft was read before it,
        // so removing the draft after it orders nothing a landing reads.
        let recorded = {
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
                writing,
                reads_all,
            };
            let recorded = land::land(
                ports,
                &request,
                &staged,
                &landing,
                self.attempts,
                &whole,
                &judge,
            )
            .await;
            let recorded = match recorded {
                Err(LandError::Conflicts(conflicts)) => Err(judge
                    .reader
                    .conflicts(conflicts)
                    .await
                    .map_err(LandError::from)?),
                recorded => recorded,
            };
            drop(one_at_a_time);
            observability::landing_gate_held(passed.elapsed());
            recorded?
        };
        let landed = land::landed(&recorded, request.attempt)?;
        // The version that landed, which is not the one read above where the attempt landed before
        // and more was recorded since. A record committed after the draft was read moves its
        // version: the draft and its instance stay open for the next landing, and the landing is
        // answered as it landed. Before `after_landing`, whose failure returns early: the instance
        // is closed either way.
        let version = recorded
            .work
            .draft
            .map_or(staged.version, |draft| draft.version.get());
        match close(
            &*self.drafts,
            &*self.cache_refs,
            repository,
            &id,
            staged.instance,
            version,
        )
        .await
        {
            Ok(()) | Err(CloseError::Drafts(DraftStoreError::Moved { .. })) => {}
            Err(CloseError::Drafts(error)) => return Err(LandError::from(error).into()),
            Err(CloseError::CacheRefs(error)) => return Err(LandError::from(error).into()),
        }
        self.after_landing
            .after_landing(repository, landed.changeset, landing.timestamp)
            .await
            .map_err(|error| LandError::ChecksNotQueued {
                landed: landed.changeset,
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
        let reader = Reader::new(
            &*self.authorisation,
            caller,
            &organisation,
            &name,
            repository,
        );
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
            // Trying more files than a diff answers for costs more than a reader of the list
            // may ask of the server.
            let conflicts = if changed.len() > MAX_DIFF_FILES {
                None
            } else {
                let tried = changed
                    .iter()
                    .map(|one| (one.path.clone(), one.change))
                    .collect();
                Some(
                    self.conflicts_with(&reader, repository, base, main, tried)
                        .await?,
                )
            };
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
        let put = self
            .proposing()
            .put(
                repository,
                name,
                &caller.author(),
                staged,
                landing,
                expected,
            )
            .await;
        if let Err(ProposalError::Changeset(LandError::Conflicts(conflicts))) = put {
            let reader = Reader::new(
                &*self.authorisation,
                caller,
                &organisation,
                &repository_name,
                repository,
            );
            return Err(ProposalError::Changeset(reader.conflicts(conflicts).await?).into());
        }
        Ok(put?)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_operator_is_told_which_side_the_time_goes_to() {
        let seconds = Duration::from_secs;
        let asking = what_to_change(seconds(60), seconds(50));
        assert!(asking.starts_with("asking the decision point"), "{asking}");
        let files = what_to_change(seconds(60), seconds(1));
        assert!(files.starts_with("reading and writing"), "{files}");
    }
}
