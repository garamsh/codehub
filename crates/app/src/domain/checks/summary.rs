//! A changeset's checks in one word, as a list of changesets shows them: whether they passed, and
//! whether the changeset was reverted.

use crate::domain::checks::job::{Job, JobState};
use crate::domain::checks::revert::Revert;

/// Where a changeset's checks stand together.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChecksState {
    /// Every check passed, by a run or from the cache.
    Passed,
    /// Every check ended, and one did not pass.
    Failed,
    /// A check has not ended.
    Running,
    /// The changeset has no checks.
    None,
}

/// A changeset's checks in one word.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ChecksSummary {
    /// Where its checks stand.
    pub state: ChecksState,
    /// Whether a revert of the changeset landed on `main`; a revert that conflicted or failed
    /// landed nothing.
    pub reverted: bool,
}

impl ChecksSummary {
    /// The summary of a changeset's `jobs`.
    #[must_use]
    pub fn of(jobs: &[Job]) -> Self {
        Self::from_parts(jobs.iter().map(|job| (job.state, job.revert.as_ref())))
    }

    /// The summary of jobs given as each one's state and revert.
    fn from_parts<'a>(jobs: impl IntoIterator<Item = (JobState, Option<&'a Revert>)>) -> Self {
        let mut any = false;
        let mut unfinished = false;
        let mut unpassed = false;
        let mut reverted = false;
        for (state, revert) in jobs {
            any = true;
            unfinished |= !state.is_finished();
            unpassed |= !state.is_passed();
            reverted |= matches!(revert, Some(Revert::Landed(_)));
        }
        let state = if !any {
            ChecksState::None
        } else if unfinished {
            ChecksState::Running
        } else if unpassed {
            ChecksState::Failed
        } else {
            ChecksState::Passed
        };
        Self { state, reverted }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::domain::store::address::Address;

    fn summary(states: &[JobState]) -> ChecksState {
        ChecksSummary::from_parts(states.iter().map(|state| (*state, None))).state
    }

    #[test]
    fn a_changeset_without_jobs_has_no_checks() {
        assert_eq!(summary(&[]), ChecksState::None);
    }

    #[test]
    fn one_job_not_ended_keeps_the_checks_running() {
        let running = JobState::Running {
            lease_expires_at: 1,
            deadline: 2,
        };
        for unended in [JobState::Waiting, JobState::Queued, running] {
            assert_eq!(
                summary(&[JobState::Failed, unended, JobState::Passed]),
                ChecksState::Running
            );
        }
    }

    #[test]
    fn ended_jobs_pass_only_where_each_passed_or_was_cached() {
        assert_eq!(
            summary(&[JobState::Passed, JobState::Cached]),
            ChecksState::Passed
        );
        for unpassed in [
            JobState::Failed,
            JobState::TimedOut,
            JobState::Cancelled,
            JobState::Skipped,
        ] {
            assert_eq!(summary(&[JobState::Passed, unpassed]), ChecksState::Failed);
        }
    }

    #[test]
    fn only_a_revert_that_landed_marks_the_changeset_reverted() {
        let landed = Revert::Landed(Address::of(b"revert"));
        let conflicted = Revert::Conflicted(BTreeSet::new());
        let failed = Revert::Failed {
            reason: "x".to_owned(),
        };
        let reverted = |revert: &Revert| {
            ChecksSummary::from_parts([(JobState::Passed, None), (JobState::Failed, Some(revert))])
                .reverted
        };
        assert!(reverted(&landed));
        assert!(!reverted(&conflicted));
        assert!(!reverted(&failed));
    }
}
