//! Deletion: what a tombstone records, and how long it is kept before the data is purged.

use crate::domain::organisation::actor::Actor;
use crate::domain::organisation::principal::{ChangedBy, PrincipalId};

/// When something was deleted, and by whom.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Deletion {
    /// Seconds since 1970-01-01T00:00:00Z.
    pub at: i64,
    /// Who deleted it.
    pub by: PrincipalId,
    /// The party that deleted it for that principal, a bot for a bot's token; `None` where the
    /// principal deleted it itself (ADR 0101).
    pub actor: Option<Actor>,
}

impl From<&Deletion> for ChangedBy {
    fn from(deletion: &Deletion) -> Self {
        Self {
            principal: deletion.by,
            actor: deletion.actor.clone(),
        }
    }
}

/// How long a deleted repository or organisation can be undeleted before its purge is due.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Retention {
    seconds: u64,
}

impl Retention {
    /// The retention where none is set: 7 days.
    pub const DEFAULT_SECONDS: u64 = 7 * 24 * 60 * 60;
    /// The shortest time between a deletion and its purge, whatever the retention.
    pub const MIN_PURGE_SECONDS: u64 = 300;

    /// A retention of `seconds`.
    #[must_use]
    pub const fn new(seconds: u64) -> Self {
        Self { seconds }
    }

    /// When the purge of what was deleted at `deleted_at` is due.
    #[must_use]
    pub fn purge_at(self, deleted_at: i64) -> i64 {
        let wait = self.seconds.max(Self::MIN_PURGE_SECONDS);
        deleted_at.saturating_add(i64::try_from(wait).unwrap_or(i64::MAX))
    }

    /// The latest time of a deletion whose purge is due at `now`.
    #[must_use]
    pub fn due_before(self, now: i64) -> i64 {
        now.saturating_sub(self.purge_at(0))
    }
}

impl Default for Retention {
    fn default() -> Self {
        Self::new(Self::DEFAULT_SECONDS)
    }
}

#[cfg(test)]
mod tests {
    use super::Retention;

    #[test]
    fn the_purge_is_due_after_the_retention_and_never_sooner_than_the_minimum() {
        assert_eq!(Retention::default().purge_at(1_000), 1_000 + 604_800);
        assert_eq!(Retention::new(3_600).purge_at(1_000), 4_600);
        assert_eq!(Retention::new(0).purge_at(1_000), 1_300);
    }

    #[test]
    fn a_deletion_is_due_from_the_time_its_purge_names() {
        assert_eq!(Retention::new(0).due_before(1_300), 1_000);
        assert_eq!(Retention::new(3_600).due_before(4_600), 1_000);
    }
}
