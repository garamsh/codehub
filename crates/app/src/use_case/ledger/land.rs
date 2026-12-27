//! Landing: a staged draft rebased onto the current `main`, its tree derived, the commit written to
//! the store with all it carries (ADR 0113), and then `main` moved to it with its record in the
//! ledger (ADR 0115, ADR 0128).

use std::collections::{BTreeMap, BTreeSet, btree_map};
use std::future::Future;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use aws_lc_rs::rand;
use chunking::{ChunkList, WHOLE_FILE_MAX};
use ledger::domain::body::Used;
use ledger::domain::digest::{CommitName, ContentDigest, EditsDigest};
use ledger::domain::edits::{ChangedPath, Entry};
use ledger::domain::field::{Count, Id, Text, Time};
use ledger::domain::landing::{self as records, Grounds, Work};
use ledger::domain::record::{Commit, How, Made, RefPosition};
use ledger::domain::who::Who;
use ledger::port::driven::landings::{Asked, Changed, Landings, Outcome};
use ledger::port::driven::ledger::{Attempt, LedgerError};
use sha2::{Digest, Sha256};
use tracing::Instrument;

use crate::domain::ledger::changeset::{Change, Changeset};
use crate::domain::ledger::merge::{self, FileVersion, Rebase};
use crate::domain::organisation::name::{DraftName, OrganisationName};
use crate::domain::organisation::principal::PrincipalId;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::derivation::{self, DerivationError, Step};
use crate::domain::store::file::{File, FileKind};
use crate::domain::store::path::Path;
use crate::domain::store::tree::{Delta, DeriveError, Tree, Trees};
use crate::domain::workspaces::draft::Draft;
use crate::observability;
use crate::port::driven::index::derived_data::{DerivedData, DerivedDataError};
use crate::port::driven::ledger::changeset_log::{ChangesetLog, ChangesetLogError};
use crate::port::driven::store::commits::{Commits, NewCommit};
use crate::port::driven::store::content_holds::ContentHolds;
use crate::port::driven::store::object_store::{ObjectStore, ObjectStoreError};
use crate::port::driving::workspaces::source_control::{
    LandError, Landed, LandedWorkspace, Landing, PathConflict,
};
use crate::use_case::index::ancestry;
use crate::use_case::index::read_file::{file_at, nothing_at};
use crate::use_case::ledger::landing_attempts::LandingAttempts;
use crate::use_case::ledger::overlap::{Meeting, meetings};

/// The ports a landing reads and writes.
#[derive(Clone, Copy)]
pub(crate) struct LandingPorts<'a> {
    /// Stores blobs.
    pub(crate) objects: &'a dyn ObjectStore,
    /// Keeps the SHA-256 of the files stored as chunks.
    pub(crate) holds: &'a dyn ContentHolds,
    /// Says what is on `main`.
    pub(crate) log: &'a dyn ChangesetLog,
    /// Holds the folders.
    pub(crate) derived: &'a dyn DerivedData,
    /// Writes the commit.
    pub(crate) commits: &'a dyn Commits,
    /// Moves `main` with its record.
    pub(crate) landings: &'a dyn Landings,
}

/// Who lands what, once for every attempt at it.
pub(crate) struct Request<'a> {
    /// The repository.
    pub(crate) repository: RepositoryId,
    /// The organisation it is in.
    pub(crate) organisation: &'a OrganisationName,
    /// Who asks.
    pub(crate) who: Who,
    /// The author text of the commit.
    pub(crate) author: String,
    /// The id of the attempt.
    pub(crate) attempt: Id,
    /// The name of the draft; none for a revert codehub makes, which no store holds.
    pub(crate) draft: Option<&'a DraftName>,
    /// The landing it undoes, for a revert.
    pub(crate) undoes: Option<RefPosition>,
}

impl Request<'_> {
    /// The repository as the ledger names it.
    fn of(&self) -> Result<Count, LandError> {
        Ok(Count::new(self.repository.value())?)
    }

    fn attempt(&self) -> Attempt {
        Attempt {
            principal: self.who.principal,
            id: self.attempt,
        }
    }

    /// What the attempt is of: the opening and the version of the draft `staged` holds.
    fn work(&self, staged: &Draft) -> Result<Work, LandError> {
        let draft = match self.draft {
            Some(name) => Some(records::Draft {
                name: Text::from(name.as_str()),
                instance: Count::new(staged.instance.get())?,
                version: Count::new(staged.version)?,
            }),
            None => None,
        };
        Ok(Work {
            repository: self.of()?,
            draft,
            undoes: self.undoes.clone(),
        })
    }

    /// What the attempt is judged on, and what it did if it landed before.
    ///
    /// # Errors
    ///
    /// [`LandError::AttemptReused`] for an attempt that did something else, and the ledger's
    /// failure.
    pub(crate) async fn grounds(&self, landings: &dyn Landings) -> Result<Grounds, LandError> {
        let asked = Asked {
            attempt: self.attempt(),
            repository: self.of()?,
            organisation: Text::from(self.organisation.as_str()),
        };
        Ok(landings.grounds(&asked).await?)
    }
}

/// `principal` as the ledger names it.
///
/// # Errors
///
/// None in truth: both are the text of a UUIDv7.
pub(crate) fn principal(principal: PrincipalId) -> Result<Id, LandError> {
    Ok(principal.to_string().parse()?)
}

/// The id of an attempt whose caller gave none, made at `timestamp`, in seconds since
/// 1970-01-01T00:00:00Z.
///
/// # Errors
///
/// [`LandError::Entropy`] where the system gives no random bytes.
pub(crate) fn new_attempt(timestamp: i64) -> Result<Id, LandError> {
    let millis = u64::try_from(timestamp).unwrap_or(0).saturating_mul(1000);
    Ok(Id::new_v7(millis, random()?))
}

fn random<const N: usize>() -> Result<[u8; N], LandError> {
    let mut bytes = [0; N];
    rand::fill(&mut bytes).map_err(|_| LandError::Entropy)?;
    Ok(bytes)
}

/// The landing the ledger answered with, as the port answers it.
///
/// # Errors
///
/// [`LandError::Ledger`] for a commit named as the store of today names none.
pub(crate) fn landed(landed: &records::Landed, attempt: Id) -> Result<Landed, LandError> {
    Ok(Landed {
        changeset: address(landed.name)?,
        position: landed.position.get(),
        change: landed.arrived.change.get(),
        version: landed.arrived.version.get(),
        attempt,
        workspace: landed.work.draft.as_ref().map(|draft| LandedWorkspace {
            instance: draft.instance.get(),
            version: draft.version.get(),
        }),
    })
}

/// The address of a commit in the store of today, whose names the ledger holds until issue #497.
fn address(name: CommitName) -> Result<Address, LandError> {
    match name {
        CommitName::Stored(digest) => Ok(Address::from_digest(digest)),
        CommitName::Sha1(_) | CommitName::Sha256(_) => Err(LandError::Ledger(
            LedgerError::Backend("a commit has a name the store does not know".to_owned()),
        )),
    }
}

/// The commit `id` with the root folder `root`, as the ledger names it until issue #497.
const fn commit(id: Address, root: Address) -> Commit {
    Commit {
        name: CommitName::Stored(*id.digest()),
        digest: ContentDigest::Stored(*root.digest()),
    }
}

/// What allows a landing.
pub(crate) struct Allowed {
    /// The permissions it uses.
    pub(crate) used: Used,
    /// When the answers of an outside among them are too old to land by.
    pub(crate) answers_until: Option<Time>,
}

/// What a landing must meet to land, judged on each attempt against what that attempt would land.
pub(crate) trait LandingJudge: Sync {
    /// What allows the landing to change `paths`, by `grounds`, whose answer had come by `read`, or
    /// by an outside asked.
    ///
    /// # Errors
    ///
    /// The [`LandError`] the landing is refused with.
    fn allow(
        &self,
        grounds: &Grounds,
        read: Instant,
        paths: &BTreeSet<&Path>,
    ) -> impl Future<Output = Result<Allowed, LandError>> + Send;

    /// Forgets what [`LandingJudge::allow`] keeps that is no longer good, since the ledger found
    /// the permissions used taken away or too old, or the repository gone.
    ///
    /// # Errors
    ///
    /// The [`LandError`] of a repository that is no longer there, and
    /// [`LandError::AnswersTooOld`] where asking again would find the same.
    fn forget(&self) -> impl Future<Output = Result<(), LandError>> + Send;

    /// Whether a landing that leaves `main` as it is may be refused for that, which says what
    /// `main` holds at the draft's paths: only to one who may read each of them. Decided before
    /// the gate and whatever `main` holds, so that neither the asking nor its failure says more.
    fn tells_unchanged(&self) -> bool;

    /// Whether `changes`, the delta rebased onto `main`, may land on `main`; the attempt moves
    /// `main` from there alone, so what is judged is what lands.
    ///
    /// # Errors
    ///
    /// The [`LandError`] the landing is refused with.
    fn judge(
        &self,
        main: Option<Address>,
        changes: &BTreeMap<Path, Change>,
    ) -> impl Future<Output = Result<(), LandError>> + Send;
}

/// The SHA-256 of whole files whose address is their chunk list's: the one the store has kept, or
/// one read from the chunks and kept then. Each is asked for once for a landing however often it
/// is tried.
#[derive(Default)]
pub(crate) struct WholeFiles(Mutex<BTreeMap<Address, [u8; 32]>>);

impl WholeFiles {
    fn known(&self, list: Address) -> Option<[u8; 32]> {
        let known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        known.get(&list).copied()
    }

    fn remember(&self, list: Address, sha256: [u8; 32]) {
        let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        known.insert(list, sha256);
    }

    /// The SHA-256 of `file`'s bytes. That of a file in one blob is its address. One the store has
    /// not kept is read chunk by chunk and kept at once, so a request that ends early leaves it.
    ///
    /// # Errors
    ///
    /// The failure of the object store or of what is kept, or of a chunk list that is none.
    async fn sha256(
        &self,
        ports: LandingPorts<'_>,
        repository: RepositoryId,
        file: File,
    ) -> Result<[u8; 32], LandError> {
        if !file.chunked {
            return Ok(*file.content.digest());
        }
        if let Some(known) = self.known(file.content) {
            return Ok(known);
        }
        if let Some(kept) = ports.holds.file_sha256(repository, file.content).await? {
            self.remember(file.content, kept);
            return Ok(kept);
        }
        let mut hasher = Sha256::new();
        for chunk in chunk_list(ports.objects, repository, file.content)
            .await?
            .chunks()
        {
            let address = Address::from_digest(chunk.digest);
            let bytes = ports.objects.get(repository, address).await?;
            // What is kept is never read again, so it is computed from the chunks' own bytes alone.
            if Address::of(&bytes) != address {
                return Err(ObjectStoreError::Backend(format!(
                    "the bytes stored as chunk {address} are not that chunk's"
                ))
                .into());
            }
            hasher.update(bytes);
        }
        let sha256 = hasher.finalize().into();
        ports
            .holds
            .keep_file_sha256(repository, file.content, sha256)
            .await?;
        self.remember(file.content, sha256);
        Ok(sha256)
    }

    /// Learns the SHA-256 of each file `changes` writes and of each it replaces in `base`, the
    /// draft's, so that what has to be read for one is read before the landing is let through. The
    /// base is read and not `main`, whose ref would be one more round trip of every landing: what
    /// `main` changed since at these paths is merged or refused.
    ///
    /// # Errors
    ///
    /// The failure of derived data, of the object store or of what is kept.
    pub(crate) async fn read_ahead(
        &self,
        ports: LandingPorts<'_>,
        repository: RepositoryId,
        base: Option<Address>,
        changes: &BTreeMap<Path, Change>,
    ) -> Result<(), LandError> {
        let root = match base {
            Some(base) => match ports.derived.root(repository, base).await {
                Ok(root) => Some(root),
                // A base the log lacks is refused by the attempt, as not on `main`.
                Err(DerivedDataError::NotFound(_)) => return Ok(()),
                Err(error) => return Err(error.into()),
            },
            None => None,
        };
        for (path, change) in changes {
            let before = file_at(ports.derived, repository, root, path).await?;
            let after = match change {
                Change::File(file) => Some(*file),
                Change::Deletion => None,
            };
            if before == after {
                continue;
            }
            for file in [before, after].into_iter().flatten() {
                self.sha256(ports, repository, file).await?;
            }
        }
        Ok(())
    }
}

async fn chunk_list(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    list: Address,
) -> Result<ChunkList, ObjectStoreError> {
    let bytes = objects.get(repository, list).await?;
    ChunkList::decode(&bytes)
        .map_err(|error| ObjectStoreError::Backend(format!("chunk list {list}: {error}")))
}

/// Lands the staged draft `staged` as `request` asks, and returns what the ledger recorded.
///
/// The draft's delta is rebased onto `main` as it is read; its parent becomes `main`, and `main`
/// moves to it only where everything it was judged on is still as it was read, in the transaction
/// of its record. Where any of it changed first, all of it is read again and the same delta judged
/// again, up to `attempts` times in all (ADR 0036, ADR 0115).
///
/// The commit is in the store before `main` moves to it, so a server that stops between the two
/// leaves `main` where it was, and a commit no ref reaches. An attempt that landed before is
/// answered with what it did, and nothing moves again.
///
/// # Errors
///
/// [`LandError::Conflicts`] where the draft conflicts with what `main` changed since its base, on
/// any attempt; what `judge` refuses with; [`LandError::MainMoved`] or [`LandError::Changed`]
/// where every attempt found something changed; [`LandError::Expired`] where the store's hold
/// ended twice; [`LandError::AttemptReused`]; and otherwise the failure of a port or of the tree
/// derivation. Nothing moves `main` on an error, save that [`LandError::Unknown`] does not know.
pub(crate) async fn land(
    ports: LandingPorts<'_>,
    request: &Request<'_>,
    staged: &Draft,
    landing: &Landing,
    attempts: LandingAttempts,
    whole: &WholeFiles,
    judge: &impl LandingJudge,
) -> Result<records::Landed, LandError> {
    let mut found = LandError::MainMoved { current: None };
    let mut lost = 0;
    let mut unknown = false;
    for tried in 1..=attempts.get() {
        let span = tracing::info_span!("landing.attempt", attempt = tried);
        let result = attempt(ports, request, staged, landing, whole, judge)
            .instrument(span)
            .await;
        match result {
            Err(error @ (LandError::MainMoved { .. } | LandError::Changed)) => {
                lost += 1;
                found = error;
            }
            // The attempt's id says what came of it: the next attempt reads it first.
            Err(error @ LandError::Unknown { .. }) if !unknown => {
                unknown = true;
                found = error;
            }
            result => {
                observability::landing_attempted(tried, lost);
                return match result {
                    // What was sent before may still commit, so no refusal since is the last word.
                    Err(_) if unknown => Err(LandError::Unknown {
                        attempt: request.attempt,
                    }),
                    result => result,
                };
            }
        }
    }
    observability::landing_attempted(lost, lost);
    if unknown {
        found = LandError::Unknown {
            attempt: request.attempt,
        };
    }
    Err(found)
}

/// One try at landing `staged`: read what it is judged on, rebase, judge, write, and move `main`.
async fn attempt(
    ports: LandingPorts<'_>,
    request: &Request<'_>,
    staged: &Draft,
    landing: &Landing,
    whole: &WholeFiles,
    judge: &impl LandingJudge,
) -> Result<records::Landed, LandError> {
    let LandingPorts {
        objects,
        holds,
        log,
        derived,
        commits,
        landings,
    } = ports;
    let repository = request.repository;
    let grounds = request
        .grounds(landings)
        .instrument(tracing::info_span!("landing.read_main"))
        .await?;
    let read = Instant::now();
    let work = request.work(staged)?;
    if let Some(before) = grounds.landed {
        return if before.work.is_same_landing(&work) {
            Ok(before)
        } else {
            Err(LandError::AttemptReused)
        };
    }
    let main = grounds.main.map(address).transpose()?;
    let rebased = rebase(
        objects,
        log,
        derived,
        repository,
        staged.base,
        main,
        staged.changes.clone(),
    )
    .instrument(tracing::info_span!("landing.rebase"))
    .await?;
    judge
        .judge(main, &rebased.changes)
        .instrument(tracing::info_span!("landing.judge"))
        .await?;
    let how = match (request.draft, rebased.merged) {
        (None, _) => How::Revert,
        (Some(_), true) => How::Merged,
        (Some(_), false) if staged.base == main => How::Sealed,
        (Some(_), false) => How::Carried,
    };
    // Only a landing keeps what a merge made: a plan and a proposal rebase too, and store nothing.
    for (list, sha256) in &rebased.chunked {
        holds.keep_file_sha256(repository, *list, *sha256).await?;
    }
    let root = match main {
        Some(main) => Some(derived.root(repository, main).await?),
        None => None,
    };
    let mut changes = rebased.changes;
    // After the judging, which is so the same whatever `main` holds at these paths.
    drop_files_held(derived, repository, root, &mut changes).await?;
    let changeset = Changeset {
        parents: main.into_iter().collect(),
        author: request.author.clone(),
        timestamp: landing.timestamp,
        message: landing.message.clone(),
        changes,
    };

    let edits = edits(ports, repository, root, &changeset, whole)
        .instrument(tracing::info_span!("landing.edits"))
        .await?;
    let added = added_objects(objects, repository, &changeset).await?;
    let new = new_commit(log, derived, repository, &changeset, added)
        .instrument(tracing::info_span!("landing.derive_trees"))
        .await?;
    // Last before the commit is written, so that an outside's answers do not grow old while files
    // are read, merged and hashed.
    let allowed = judge
        .allow(&grounds, read, &staged.changes.keys().collect())
        .instrument(tracing::info_span!("landing.allow"))
        .await?;
    // Only after the permissions are judged, and told to who may read the paths alone: to another
    // the answer is the same whatever `main` holds there.
    if changeset.changes.is_empty() && judge.tells_unchanged() {
        return Err(nothing_to_land(derived, repository, main, staged).await?);
    }
    let mut record = records::Landing {
        work,
        grounds,
        who: request.who.clone(),
        before: main.zip(root).map(|(main, root)| commit(main, root)),
        after: commit(new.id(), new.root),
        edits,
        made: Made {
            how: how.into(),
            tool: None,
            tool_version: None,
        },
        used: allowed.used,
        salt: random()?,
        organisation: Text::from(request.organisation.as_str()),
        answers_until: allowed.answers_until,
        held_until: Time::from_unix_micros(0)?,
    };
    // Twice: a hold that ended is taken again once by the server itself (ADR 0115).
    for _ in 0..2 {
        let until = commits
            .write(repository, &new)
            .instrument(tracing::info_span!("landing.append"))
            .await
            .map_err(ObjectStoreError::from)?;
        record.held_until = Time::from_unix_micros(until.saturating_mul(1_000_000))?;
        let outcome = landings
            .land(request.attempt(), &record)
            .instrument(tracing::info_span!("landing.swap"))
            .await
            .map_err(|error| {
                if let LedgerError::Unknown(cause) = &error {
                    tracing::warn!(cause, "the outcome of a landing is not known");
                    LandError::Unknown {
                        attempt: request.attempt,
                    }
                } else {
                    LandError::from(error)
                }
            })?;
        match outcome {
            Outcome::Landed(landed) => return Ok(landed),
            Outcome::Moved(current) => {
                return Err(LandError::MainMoved {
                    current: current.map(address).transpose()?,
                });
            }
            Outcome::Changed(Changed::Permissions) => {
                judge.forget().await?;
                return Err(LandError::Changed);
            }
            Outcome::Changed(Changed::Term | Changed::Rules) => return Err(LandError::Changed),
            Outcome::Expired => {}
        }
    }
    Err(LandError::Expired)
}

/// Why `staged`, which changes nothing on `main`, lands nothing: it changes nothing on its own
/// base either, or `main` has had its changes since.
async fn nothing_to_land(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    main: Option<Address>,
    staged: &Draft,
) -> Result<LandError, DerivedDataError> {
    if staged.base == main {
        return Ok(LandError::NothingChanged);
    }
    let mut changes = staged.changes.clone();
    drop_deletions_of_nothing(derived, repository, staged.base, &mut changes).await?;
    let root = match staged.base {
        Some(base) => Some(derived.root(repository, base).await?),
        None => None,
    };
    drop_files_held(derived, repository, root, &mut changes).await?;
    Ok(if changes.is_empty() {
        LandError::NothingChanged
    } else {
        LandError::AlreadyOnMain
    })
}

/// Removes from `changes` each file the tree at `root` holds already at its path, with the same
/// content and kind.
async fn drop_files_held(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    root: Option<Address>,
    changes: &mut BTreeMap<Path, Change>,
) -> Result<(), DerivedDataError> {
    let mut held = Vec::new();
    for (path, change) in changes.iter() {
        if let Change::File(file) = change
            && file_at(derived, repository, root, path).await? == Some(*file)
        {
            held.push(path.clone());
        }
    }
    for path in held {
        changes.remove(&path);
    }
    Ok(())
}

/// The digest of what `changeset` changes in the tree at `root`, its parent's; none where it
/// changes nothing (ADR 0115, "The digest of the edits").
async fn edits(
    ports: LandingPorts<'_>,
    repository: RepositoryId,
    root: Option<Address>,
    changeset: &Changeset,
    whole: &WholeFiles,
) -> Result<Option<EditsDigest>, LandError> {
    let mut changed = Vec::with_capacity(changeset.changes.len());
    for (path, change) in &changeset.changes {
        let before = file_at(ports.derived, repository, root, path).await?;
        let after = match change {
            Change::File(file) => Some(*file),
            Change::Deletion => None,
        };
        if before == after {
            continue;
        }
        let mut entries = [None, None];
        for (entry, file) in entries.iter_mut().zip([before, after]) {
            if let Some(file) = file {
                let sha256 = whole.sha256(ports, repository, file).await?;
                *entry = Some(match file.kind {
                    FileKind::Regular => Entry::file_of(false, sha256),
                    FileKind::Executable => Entry::file_of(true, sha256),
                    FileKind::Symlink => Entry::link_of(sha256),
                });
            }
        }
        let [before, after] = entries;
        // A file stored whole and the same file stored in chunks are one content.
        if before != after {
            changed.push(ChangedPath {
                path: path.to_bytes(),
                before,
                after,
            });
        }
    }
    Ok(EditsDigest::of(changed))
}

/// A landing's delta against `main`.
pub(crate) struct Rebased {
    /// What it changes there.
    pub(crate) changes: BTreeMap<Path, Change>,
    /// Whether a file of it was merged with what `main` changed.
    pub(crate) merged: bool,
    /// The chunk list of each merged file stored in chunks, with the file's SHA-256.
    pub(crate) chunked: Vec<(Address, [u8; 32])>,
}

/// [`overlapped`], without the deletions of what `main` has nothing at, which change nothing
/// there and derive no tree.
pub(crate) async fn rebase(
    objects: &dyn ObjectStore,
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    base: Option<Address>,
    main: Option<Address>,
    landing: BTreeMap<Path, Change>,
) -> Result<Rebased, LandError> {
    let mut rebased = overlapped(objects, log, derived, repository, base, main, landing).await?;
    drop_deletions_of_nothing(derived, repository, main, &mut rebased.changes).await?;
    Ok(rebased)
}

/// Removes from `changes` each deletion of a path the changeset `at` has nothing at, which
/// changes nothing there and derives no tree.
pub(crate) async fn drop_deletions_of_nothing(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    at: Option<Address>,
    changes: &mut BTreeMap<Path, Change>,
) -> Result<(), DerivedDataError> {
    let root = match at {
        Some(at) => Some(derived.root(repository, at).await?),
        None => None,
    };
    let mut absent = Vec::new();
    for (path, change) in changes.iter() {
        if *change == Change::Deletion && nothing_at(derived, repository, root, path).await? {
            absent.push(path.clone());
        }
    }
    for path in absent {
        changes.remove(&path);
    }
    Ok(())
}

/// The landing's delta against `main`: unchanged where no path overlaps what `main` changed since
/// `base`, and merged where paths overlap. What `main` changed is the difference between the
/// folders of the two, whatever was landed and undone between them (ADR 0113).
async fn overlapped(
    objects: &dyn ObjectStore,
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    base: Option<Address>,
    main: Option<Address>,
    landing: BTreeMap<Path, Change>,
) -> Result<Rebased, LandError> {
    let whole = |changes| Rebased {
        changes,
        merged: false,
        chunked: Vec::new(),
    };
    if base == main {
        return Ok(whole(landing));
    }
    require_on_main(log, derived, repository, base, main).await?;
    let mut roots = [None, None];
    for (root, at) in roots.iter_mut().zip([base, main]) {
        if let Some(at) = at {
            *root = Some(derived.root(repository, at).await?);
        }
    }

    // Blobs are loaded only for the paths both sides change.
    let mut base_versions = BTreeMap::new();
    let mut ours = BTreeMap::new();
    let mut theirs = BTreeMap::new();
    for (path, Meeting { before, after }) in
        meetings(derived, repository, roots, landing.keys()).await?
    {
        let Some(change) = landing.get(&path) else {
            continue;
        };
        if let Some(file) = before {
            base_versions.insert(path.clone(), version(objects, repository, file).await?);
        }
        let main_change = after.map_or(Change::Deletion, Change::File);
        ours.insert(
            path.clone(),
            merge_change(objects, repository, main_change).await?,
        );
        theirs.insert(path, merge_change(objects, repository, *change).await?);
    }

    match merge::rebase(&base_versions, &ours, &theirs) {
        Ok(Rebase::Reparent) => Ok(whole(landing)),
        Ok(Rebase::Merge(merged)) => {
            let mut changes = landing;
            changes.retain(|path, _| !ours.contains_key(path));
            let mut chunked = Vec::new();
            for (path, change) in merged {
                let (change, sha256) = stored(objects, repository, change).await?;
                if let (Change::File(file), Some(sha256)) = (change, sha256) {
                    chunked.push((file.content, sha256));
                }
                changes.insert(path, change);
            }
            Ok(Rebased {
                changes,
                merged: true,
                chunked,
            })
        }
        Err(conflicts) => Err(LandError::Conflicts(
            conflicts
                .paths()
                .iter()
                .map(|(path, conflict)| (path.clone(), PathConflict::File(*conflict)))
                .collect(),
        )),
    }
}

/// Refuses a `base` that is neither `main` nor a first-parent ancestor of it.
async fn require_on_main(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    base: Option<Address>,
    main: Option<Address>,
) -> Result<(), LandError> {
    let Some(base) = base else { return Ok(()) };
    let Some(main) = main else {
        return Err(LandError::BaseNotOnMain);
    };
    match ancestry::is_first_parent_ancestor::<LandError>(log, derived, repository, base, main)
        .await
    {
        Ok(true) => Ok(()),
        Ok(false) => Err(LandError::BaseNotOnMain),
        // A base the log does not hold is not on main either.
        Err(LandError::Log(ChangesetLogError::NotFound(missing))) if missing == base => {
            Err(LandError::BaseNotOnMain)
        }
        Err(error) => Err(error),
    }
}

async fn version(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    file: File,
) -> Result<FileVersion, LandError> {
    Ok(FileVersion {
        kind: file.kind,
        chunked: file.chunked,
        content: objects.get(repository, file.content).await?,
    })
}

async fn merge_change(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    change: Change,
) -> Result<merge::Change, LandError> {
    Ok(match change {
        Change::Deletion => merge::Change::Delete,
        Change::File(file) => merge::Change::Write(version(objects, repository, file).await?),
    })
}

/// A merged change as a delta records it, its content stored in the object store, and the SHA-256
/// of the file where it is stored in chunks.
async fn stored(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    change: merge::Change,
) -> Result<(Change, Option<[u8; 32]>), LandError> {
    Ok(match change {
        merge::Change::Delete => (Change::Deletion, None),
        merge::Change::Write(version) => {
            // A text merge can outgrow what one blob holds (ADR 0082).
            let cut = !version.chunked
                && u64::try_from(version.content.len()).is_ok_and(|size| size > WHOLE_FILE_MAX);
            let (content, sha256) = if cut {
                let sha256 = Sha256::digest(&version.content).into();
                let list = put_chunked(objects, repository, &version.content).await?;
                (list, Some(sha256))
            } else {
                (objects.put(repository, version.content).await?, None)
            };
            let file = File {
                kind: version.kind,
                chunked: version.chunked || cut,
                content,
            };
            (Change::File(file), sha256)
        }
    })
}

/// Stores `bytes`, which are above what one blob holds, as chunks and returns the address of
/// their list.
async fn put_chunked(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    bytes: &[u8],
) -> Result<Address, ObjectStoreError> {
    let list =
        ChunkList::of(bytes).map_err(|error| ObjectStoreError::Backend(error.to_string()))?;
    let mut rest = bytes;
    for chunk in list.chunks() {
        // The lengths add up to the length of `bytes`, which was cut to make them.
        let (head, tail) = rest.split_at(rest.len().min(chunk.length as usize));
        objects.put(repository, head.to_vec()).await?;
        rest = tail;
    }
    objects.put(repository, list.encode()).await
}

/// Every object of the files `changeset` writes: their contents, and the chunks of the chunked ones.
pub(crate) async fn added_objects(
    objects: &dyn ObjectStore,
    repository: RepositoryId,
    changeset: &Changeset,
) -> Result<Vec<Address>, ObjectStoreError> {
    let mut added = BTreeSet::new();
    for file in changeset.files() {
        added.insert(file.content);
        if file.chunked {
            let list = chunk_list(objects, repository, file.content).await?;
            let chunks = list.chunks().iter();
            added.extend(chunks.map(|chunk| Address::from_digest(chunk.digest)));
        }
    }
    Ok(added.into_iter().collect())
}

/// `changeset` as the store takes it: with the trees derived for it and its skip list entry.
/// `adds` are the objects of the files it writes.
pub(crate) async fn new_commit(
    log: &dyn ChangesetLog,
    derived: &dyn DerivedData,
    repository: RepositoryId,
    changeset: &Changeset,
    adds: Vec<Address>,
) -> Result<NewCommit, LandError> {
    let trees = derive_trees(derived, repository, changeset).await?;
    let parent = changeset.parents.first().copied();
    let skip = ancestry::entry_on::<LandError>(log, derived, repository, parent).await?;
    Ok(NewCommit {
        encoding: changeset.encode()?,
        root: trees.value,
        folders: trees.objects,
        skip,
        adds,
    })
}

/// Derives `changeset`'s trees, loading each tree the derivation asks for.
pub(crate) async fn derive_trees(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    changeset: &Changeset,
) -> Result<Step<Address, Tree>, LandError> {
    derive_trees_knowing(derived, repository, changeset, &mut BTreeMap::new()).await
}

/// [`derive_trees`], reading into `known` the trees it does not hold yet, so deriving again from
/// fewer changes reads none twice.
pub(crate) async fn derive_trees_knowing(
    derived: &dyn DerivedData,
    repository: RepositoryId,
    changeset: &Changeset,
    known: &mut BTreeMap<Address, Tree>,
) -> Result<Step<Address, Tree>, LandError> {
    let mut roots = Vec::with_capacity(changeset.parents.len());
    for parent in &changeset.parents {
        roots.push(derived.root(repository, *parent).await?);
    }
    // Every subtree the delta reaches, each walked to once: deriving again after each missing
    // one would walk the delta as often as it reaches directories.
    if let Some(&root) = roots.first() {
        let delta = Delta::new(&changeset.changes);
        let parent = match known.entry(root) {
            btree_map::Entry::Occupied(held) => held.into_mut(),
            btree_map::Entry::Vacant(free) => free.insert(derived.tree(repository, root).await?),
        };
        let mut reads = delta.reads(parent);
        while let Some(address) = reads.unread(known) {
            let tree = derived.tree(repository, address).await?;
            known.insert(address, tree);
        }
    }
    loop {
        match derivation::derive(&Trees { known }, changeset, &roots) {
            Ok(step) => return Ok(step),
            Err(DerivationError::Step(DeriveError::MissingTree(address))) => {
                let tree = derived.tree(repository, address).await?;
                known.insert(address, tree);
            }
            // ADR 0019: a file left where a directory is, or under a file, conflicts on the path
            // holding the file.
            Err(DerivationError::Step(
                DeriveError::IsADirectory(path) | DeriveError::NotADirectory(path),
            )) => {
                return Err(LandError::Conflicts(BTreeMap::from([(
                    path,
                    PathConflict::FileAgainstDirectory,
                )])));
            }
            Err(
                error @ (DerivationError::ParentCount { .. }
                | DerivationError::Step(DeriveError::NotFound(_) | DeriveError::Encode(_))),
            ) => return Err(LandError::Tree(error)),
        }
    }
}
