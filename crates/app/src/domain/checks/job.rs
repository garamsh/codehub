//! Jobs: one check of one changeset, queued for a runner to take (ADR 0034).

use std::fmt;

use crate::domain::checks::check::{CheckDefinition, CheckId, CheckKey, CheckScope};
use crate::domain::checks::revert::Revert;
use crate::domain::checks::runner::RegistrationId;
use crate::domain::organisation::name::OrganisationName;
use crate::domain::organisation::repository::RepositoryId;
use crate::domain::store::address::Address;
use crate::domain::store::file::File;
use crate::domain::store::path::{Path, Prefix};
use crate::domain::store::tree::Tree;

/// The most output a job keeps, in bytes: the tail of what the runner reported.
pub const OUTPUT_LIMIT: usize = 65_536;

/// How long, in seconds, a job given back to the queue for the first time waits before it can be
/// claimed again.
pub const FIRST_RELEASE_WAIT: i64 = 10;

/// The longest a job given back to the queue waits before it can be claimed again, in seconds.
pub const MAX_RELEASE_WAIT: i64 = 300;

/// A job: opaque, assigned by the job queue.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct JobId(u64);

impl JobId {
    /// The identifier a queue assigns from `value`; distinct values are distinct jobs.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// The number the identifier was made from; [`JobId::new`] of it is this identifier.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Where a job is in its life.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobState {
    /// Waiting for the checks it needs to pass, so that it can be keyed; not yet for a runner.
    Waiting,
    /// Waiting for a runner.
    Queued,
    /// A runner holds it.
    Running {
        /// When the runner's lease lapses unless it heartbeats, in seconds since
        /// 1970-01-01T00:00:00Z. A lapsed lease puts the job back in the queue.
        lease_expires_at: i64,
        /// When the job times out, in seconds since 1970-01-01T00:00:00Z. Heartbeats do not move
        /// it.
        deadline: i64,
    },
    /// The runner reported success.
    Passed,
    /// The runner reported failure, or the check definitions could not be read.
    Failed,
    /// The deadline passed before the runner reported.
    TimedOut,
    /// An administrator cancelled the job.
    Cancelled,
    /// A check it needs did not pass, so it was never queued. It has not passed.
    Skipped,
    /// Its key had already passed, so it was not queued and takes the result of the run that
    /// passed.
    Cached,
}

impl JobState {
    /// Whether the job has ended, so that it will never run again.
    #[must_use]
    pub const fn is_finished(self) -> bool {
        match self {
            Self::Waiting | Self::Queued | Self::Running { .. } => false,
            Self::Passed
            | Self::Failed
            | Self::TimedOut
            | Self::Cancelled
            | Self::Skipped
            | Self::Cached => true,
        }
    }

    /// Whether the check passed, by a run or from the cache.
    #[must_use]
    pub const fn is_passed(self) -> bool {
        matches!(self, Self::Passed | Self::Cached)
    }
}

/// What becomes of a waiting job once the checks it needs have ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Resolution {
    /// Queue it for a runner, under `key`.
    Queue {
        /// The key of the check.
        key: CheckKey,
    },
    /// Record it as passed from the cache: `key` already passed, with `output_tree`.
    Cache {
        /// The key of the check.
        key: CheckKey,
        /// The output tree of the run that passed.
        output_tree: Address,
    },
    /// Record it as skipped: a check it needs did not pass.
    Skip,
}

/// What a job says before the queue has given it an identifier.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct NewJob {
    /// The organisation of the repository.
    pub organisation: OrganisationName,
    /// The repository the changeset is in.
    pub repository: RepositoryId,
    /// The landed changeset the check runs against.
    pub changeset: Address,
    /// The check.
    pub check: CheckDefinition,
}

/// A job as the queue holds it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Job {
    /// Names the job.
    pub id: JobId,
    /// The organisation of the repository.
    pub organisation: OrganisationName,
    /// The repository the changeset is in.
    pub repository: RepositoryId,
    /// The landed changeset the check runs against.
    pub changeset: Address,
    /// The check.
    pub check: CheckDefinition,
    /// Where the job is.
    pub state: JobState,
    /// What the result depends on; set once the checks the job needs have passed, and `None` for
    /// a job that was skipped or recorded as failed before it could be keyed.
    pub key: Option<CheckKey>,
    /// The tree the run recorded as its output; set where the job passed or took a cached result.
    pub output_tree: Option<Address>,
    /// The registration that took the job; set from the claim on, and cleared where the lease
    /// lapses and the job returns to the queue.
    pub runner: Option<RegistrationId>,
    /// The exit code the runner reported.
    pub exit_code: Option<i32>,
    /// The tail of the output the runner reported, at most [`OUTPUT_LIMIT`] bytes.
    pub output: Vec<u8>,
    /// What came of reverting the changeset because this check failed or timed out; `None` where
    /// no revert was attempted for this job.
    pub revert: Option<Revert>,
    /// When the job was queued, claimed and ended.
    pub times: JobTimes,
}

/// When a job last moved, in seconds since 1970-01-01T00:00:00Z by the clock of whatever keeps
/// the job; each `None` where the job has not come that far, or where it was recorded before the
/// time was kept. Reported, and decided by nothing.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct JobTimes {
    /// When the job was last queued for a runner; `None` for one that never was.
    pub queued_at: Option<i64>,
    /// When the claim that holds it, or that ran it, took it; cleared where it is queued again.
    pub started_at: Option<i64>,
    /// When it ended, however it ended.
    pub ended_at: Option<i64>,
}

/// How a runner says a job ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    /// The check passed.
    Passed,
    /// The check failed.
    Failed,
    /// The runner enforced the check's timeout and stopped it.
    TimedOut,
    /// The runner stopped the check because it was cancelled.
    Cancelled,
}

impl Outcome {
    /// The state a job ends in when a runner reports this outcome.
    #[must_use]
    pub const fn state(self) -> JobState {
        match self {
            Self::Passed => JobState::Passed,
            Self::Failed => JobState::Failed,
            Self::TimedOut => JobState::TimedOut,
            Self::Cancelled => JobState::Cancelled,
        }
    }
}

/// What a runner reports when its job ends.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct JobResult {
    /// How it ended.
    pub outcome: Outcome,
    /// The command's exit code; `None` where the runner never started it.
    pub exit_code: Option<i32>,
    /// The command's output; only its tail is kept.
    pub output: Vec<u8>,
}

/// A file a job left under its `outputs` or `caches`, which the runner has uploaded.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProducedFile {
    /// Where the file is in the repository, from the root.
    pub path: Path,
    /// The file's mode and the address of its bytes.
    pub file: File,
}

/// The files a job left, which a runner reports with its result.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Produced {
    /// The files under the check's `outputs`.
    pub outputs: Vec<ProducedFile>,
    /// The files under the check's `caches`.
    pub caches: Vec<ProducedFile>,
}

/// What a cache ref records: the tree of a cache, the changeset whose job left it, and the
/// digest of what that job's check declared it reads (ADR 0112).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CacheRef {
    /// The tree of the cache, rooted at the cache path.
    pub tree: Address,
    /// The landed changeset of the job that left the tree.
    pub changeset: Address,
    /// The [`CheckDefinition::declared_digest`] of the check whose job left the tree; a check
    /// that declares another finds no cache here.
    pub declared: Address,
}

impl CacheRef {
    /// Whether `check` may start from this cache: it declares what the check that left it did.
    #[must_use]
    pub fn serves(&self, check: &CheckDefinition) -> bool {
        self.declared == check.declared_digest()
    }
}

/// What a cache ref is kept under (ADR 0112): the check, its scope and one of its cache paths,
/// relative to its folder. A check starts from no other check's cache, and a check that is renamed
/// or whose scope changes starts from an empty one.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct CacheKey {
    /// The check that keeps the cache.
    pub check: CheckId,
    /// The check's scope when it kept it.
    pub scope: CheckScope,
    /// The cache path, relative to the check's folder.
    pub path: Path,
}

impl Job {
    /// The paths the check declares as outputs, from the repository root.
    #[must_use]
    pub fn output_prefixes(&self) -> Vec<Prefix> {
        self.check
            .outputs
            .iter()
            .map(|path| under(&self.check.folder, path))
            .collect()
    }

    /// The paths the check declares as caches, from the repository root.
    #[must_use]
    pub fn cache_prefixes(&self) -> Vec<Prefix> {
        self.check
            .caches
            .iter()
            .map(|path| under(&self.check.folder, path))
            .collect()
    }
}

/// `path` below `folder`, from the repository root.
fn under(folder: &Prefix, path: &Path) -> Prefix {
    let mut components = folder.components().to_vec();
    components.extend_from_slice(path.components());
    Prefix::new(components)
}

/// How the command of a job ended, as the job's own agent reports it (ADR 0077).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum End {
    /// It exited with this code.
    Exited(i32),
    /// This signal ended it.
    Signalled(u8),
    /// It never started.
    NotStarted,
}

/// Why a runner should stop a job it still holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StopReason {
    /// An administrator cancelled the job.
    Cancelled,
    /// The job passed its deadline.
    TimedOut,
}

/// What a runner learns from a heartbeat.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Heartbeat {
    /// The lease is extended; keep running.
    Continue,
    /// Stop: the job is over.
    Stop(StopReason),
    /// The job's own agent has reported it: the runner removes its environment and reports
    /// nothing.
    Ended,
}

/// Where the checks a check needs stand among the jobs of a changeset.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Needs {
    /// A check it needs has not ended.
    Waiting,
    /// A check it needs did not pass, or has no key to give.
    Skipped,
    /// Every check it needs passed, each with its key and output tree, in the order of its `needs`.
    Passed(Vec<(CheckKey, Address)>),
}

/// Where one check stands for a check that needs it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Standing {
    /// It has not ended.
    Open,
    /// It passed, with its key and output tree.
    Passed(CheckKey, Address),
    /// It did not pass, or has no key to give.
    NotPassed,
}

impl Job {
    /// Where this job stands for a check that needs its check.
    #[must_use]
    pub fn standing(&self) -> Standing {
        if !self.state.is_finished() {
            return Standing::Open;
        }
        match (self.state.is_passed(), self.key) {
            (true, Some(key)) => {
                Standing::Passed(key, self.output_tree.unwrap_or_else(empty_output_tree))
            }
            (true, None) | (false, _) => Standing::NotPassed,
        }
    }
}

impl Needs {
    /// Where the checks `check` needs stand among `jobs`, the jobs of its changeset. A need is the
    /// first job of its check, whether the key of `check` or its grant asks.
    #[must_use]
    pub fn of(check: &CheckDefinition, jobs: &[Job]) -> Self {
        Self::by(check, |id| {
            jobs.iter()
                .find(|other| other.check.id() == *id)
                .map_or(Standing::NotPassed, Job::standing)
        })
    }

    /// Where the checks `check` needs stand, as `standing` says of each; the first need that has
    /// not passed decides, as it comes in the order of `needs`.
    #[must_use]
    pub fn by(check: &CheckDefinition, standing: impl Fn(&CheckId) -> Standing) -> Self {
        let mut passed = Vec::new();
        for id in check.needed() {
            match standing(&id) {
                Standing::Open => return Self::Waiting,
                Standing::NotPassed => return Self::Skipped,
                Standing::Passed(key, output) => passed.push((key, output)),
            }
        }
        Self::Passed(passed)
    }
}

/// The output tree of a run that records none: the empty tree, which a run records where it
/// passed with no output, or did not pass.
#[must_use]
pub fn empty_output_tree() -> Address {
    // An empty tree always has an encoding, so the fallback is never taken.
    Tree::default()
        .address()
        .unwrap_or_else(|_| Address::of(&[]))
}

/// The last [`OUTPUT_LIMIT`] bytes of `output`.
#[must_use]
pub fn output_tail(output: &[u8]) -> Vec<u8> {
    let start = output.len().saturating_sub(OUTPUT_LIMIT);
    output.get(start..).unwrap_or_default().to_vec()
}

/// How long, in seconds, a job given back to the queue for the `releases`th time waits before it
/// can be claimed again: [`FIRST_RELEASE_WAIT`], doubled with each release after the first, up to
/// [`MAX_RELEASE_WAIT`]. A job that cannot run, as where its secrets cannot be opened (ADR 0111),
/// so leaves the front of the queue to the jobs behind it.
#[must_use]
pub fn release_wait(releases: u32) -> i64 {
    // 32 doublings pass the most wait by far, and keep the shift in range.
    let doublings = releases.saturating_sub(1).min(32);
    FIRST_RELEASE_WAIT
        .saturating_mul(1 << doublings)
        .min(MAX_RELEASE_WAIT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_wait_doubles_from_the_first_to_the_most() {
        let waits: Vec<i64> = (1..=7).map(release_wait).collect();
        assert_eq!(waits, [10, 20, 40, 80, 160, 300, 300]);
        assert_eq!(release_wait(0), FIRST_RELEASE_WAIT);
        assert_eq!(release_wait(u32::MAX), MAX_RELEASE_WAIT);
    }

    #[test]
    fn keeps_the_end_of_output_past_the_limit() {
        let mut output = vec![b'a'; OUTPUT_LIMIT];
        output.push(b'z');
        let tail = output_tail(&output);
        assert_eq!(tail.len(), OUTPUT_LIMIT);
        assert_eq!(tail.last(), Some(&b'z'));
        assert_eq!(tail.first(), Some(&b'a'));
        assert_eq!(output_tail(b"short"), b"short".to_vec());
    }

    #[test]
    fn only_the_ended_states_are_finished() {
        assert!(!JobState::Waiting.is_finished());
        assert!(!JobState::Queued.is_finished());
        assert!(
            !JobState::Running {
                lease_expires_at: 0,
                deadline: 0
            }
            .is_finished()
        );
        assert!(JobState::Passed.is_finished());
        assert!(JobState::Failed.is_finished());
        assert!(JobState::TimedOut.is_finished());
        assert!(JobState::Cancelled.is_finished());
        assert!(JobState::Skipped.is_finished());
        assert!(JobState::Cached.is_finished());
    }

    #[test]
    fn only_a_run_that_passed_or_a_cached_result_is_passed() {
        assert!(JobState::Passed.is_passed());
        assert!(JobState::Cached.is_passed());
        assert!(!JobState::Skipped.is_passed());
        assert!(!JobState::Failed.is_passed());
        assert!(!JobState::Waiting.is_passed());
    }
}
