//! Drafts: pending work, identified by (repository, principal, draft name) and staged path by
//! path (ADR 0012). A draft is the caller's workspace, with a description (ADR 0048).

use std::collections::BTreeMap;
use std::fmt;

use crate::domain::ledger::changeset::Change;
use crate::domain::organisation::actor::Actor;
use crate::domain::organisation::name::DraftName;
use crate::domain::organisation::principal::PrincipalId;
use crate::domain::store::address::Address;
use crate::domain::store::file::File;
use crate::domain::store::path::Path;

/// A draft inside its repository: a principal's draft of that name.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct DraftId {
    /// Whose draft it is.
    pub principal: PrincipalId,
    /// What the principal calls it.
    pub name: DraftName,
}

impl fmt::Display for DraftId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.principal, self.name)
    }
}

/// One opening of a draft. Landing closes an instance, and opening the same name again starts a
/// new one (ADR 0051).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Instance(u64);

impl Instance {
    /// The instance a store numbered `number`.
    #[must_use]
    pub const fn new(number: u64) -> Self {
        Self(number)
    }

    /// The number the store gave the instance.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for Instance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A staged draft: its instance and version, the changeset it was based on, its description and
/// the changes staged so far.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Draft {
    /// The opening of the draft this is.
    pub instance: Instance,
    /// 0 when the draft opens, and one more each time its changes are recorded; describing it does
    /// not change it (ADR 0051).
    pub version: u64,
    /// `main` when the draft was first staged; `None` where `main` was unset.
    pub base: Option<Address>,
    /// What the work is for; a landing without a message takes it as the message. Empty until set.
    pub description: String,
    /// When the draft was opened, last recorded into or last described, in seconds since
    /// 1970-01-01T00:00:00Z, as the store told the time (ADR 0075).
    pub recorded_at: i64,
    /// The staged paths, each with its latest change.
    pub changes: BTreeMap<Path, Change>,
    /// The party that opened the draft for its principal, a bot for a bot's token; `None` where
    /// the principal opened it itself (ADR 0101).
    pub actor: Option<Actor>,
}

/// What a draft's change to a path does against the base's file at that path.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChangeStatus {
    /// The base holds no file at the path and the draft writes one.
    Added,
    /// The base holds a file at the path and the draft writes a different one.
    Modified,
    /// The base holds a file at the path and the draft removes it.
    Deleted,
}

impl ChangeStatus {
    /// The status of `change` where the base holds `base` at the path; `None` where the change
    /// leaves the path as the base holds it.
    #[must_use]
    pub fn of(base: Option<File>, change: Change) -> Option<Self> {
        match (base, change) {
            (None, Change::Deletion) => None,
            (None, Change::File(_)) => Some(Self::Added),
            (Some(_), Change::Deletion) => Some(Self::Deleted),
            (Some(base), Change::File(file)) => (base != file).then_some(Self::Modified),
        }
    }
}

/// What a snapshot does to one path of a draft.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edit {
    /// Records the change, replacing an earlier one to the path.
    Record(Change),
    /// Removes the path's change, so the path is as the base holds it.
    Restore,
}

/// What must hold in a draft for a write to it to be recorded (ADR 0103).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Precondition {
    /// The draft holds `path` as `entry`: its change where it has one, its base's file
    /// otherwise; or holds nothing at `path` where `entry` is `None`.
    Path {
        /// The path.
        path: Path,
        /// The file the draft holds there, or `None` for none.
        entry: Option<File>,
    },
}

impl Precondition {
    /// The path the precondition reads.
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Self::Path { path, .. } => path,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::store::file::FileKind;

    fn file(content: &str, kind: FileKind) -> File {
        File {
            chunked: false,
            kind,
            content: Address::of(content.as_bytes()),
        }
    }

    #[test]
    fn a_change_is_added_modified_or_deleted_against_the_base_file() {
        let one = file("one", FileKind::Regular);
        let two = file("two", FileKind::Regular);
        assert_eq!(
            ChangeStatus::of(None, Change::File(one)),
            Some(ChangeStatus::Added)
        );
        assert_eq!(
            ChangeStatus::of(Some(one), Change::File(two)),
            Some(ChangeStatus::Modified)
        );
        assert_eq!(
            ChangeStatus::of(Some(one), Change::File(file("one", FileKind::Executable))),
            Some(ChangeStatus::Modified)
        );
        assert_eq!(
            ChangeStatus::of(Some(one), Change::Deletion),
            Some(ChangeStatus::Deleted)
        );
    }

    #[test]
    fn a_change_that_leaves_the_base_file_has_no_status() {
        let one = file("one", FileKind::Regular);
        assert_eq!(ChangeStatus::of(Some(one), Change::File(one)), None);
        assert_eq!(ChangeStatus::of(None, Change::Deletion), None);
    }
}
