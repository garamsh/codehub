//! What a reader is shown of a repository's changesets: who made each, when and why, a folder's
//! entries with the changeset that last changed each, and a page of a first-parent history.

use crate::domain::ledger::changeset::Changeset;
use crate::domain::organisation::actor::bot_in;
use crate::domain::store::address::Address;
use crate::domain::store::file::FileKind;
use crate::domain::store::path::Component;

/// The most changesets one request walks along a first-parent chain. A folder entry whose last
/// change is not among them has none, and a history page filtered by path ends there with where to
/// go on.
pub const WALK_LIMIT: usize = 10_000;

/// Who made a changeset, when and why.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct About {
    /// The author text, as blame and history show it.
    pub author: String,
    /// The subject of the bot the author text names (ADR 0101), where it names one.
    pub actor: Option<String>,
    /// When, in seconds since 1970-01-01T00:00:00Z.
    pub timestamp: i64,
    /// Why.
    pub message: String,
}

impl About {
    /// What `changeset` says of itself.
    #[must_use]
    pub fn of(changeset: &Changeset) -> Self {
        Self {
            author: changeset.author.clone(),
            actor: bot_in(&changeset.author).map(str::to_owned),
            timestamp: changeset.timestamp,
            message: changeset.message.clone(),
        }
    }
}

/// A changeset as a reader of its repository sees it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ChangesetInfo {
    /// Its identifier.
    pub id: Address,
    /// Its parents' identifiers, the first first.
    pub parents: Vec<Address>,
    /// Who made it, when and why; `None` where the reader may read none of the paths it changes
    /// (ADR 0112).
    pub about: Option<About>,
}

/// One page of a first-parent history.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ChangesetPage {
    /// The changesets, newest first.
    pub changesets: Vec<ChangesetInfo>,
    /// Where the next page starts; `None` where the history ends.
    pub next: Option<Address>,
}

/// What a folder's entry is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EntryKind {
    /// A folder.
    Folder,
    /// A file of this mode.
    File(FileKind),
}

/// The changeset that last changed an entry.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LastChange {
    /// Its identifier.
    pub changeset: Address,
    /// Who made it, when and why.
    pub about: About,
}

/// One entry of a folder.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FolderEntry {
    /// Its name in the folder.
    pub name: Component,
    /// What it is.
    pub kind: EntryKind,
    /// The newest changeset on the first-parent chain that changed a path the reader may read at
    /// or under the entry; `None` where none of the changesets read finds one.
    pub last: Option<LastChange>,
}
