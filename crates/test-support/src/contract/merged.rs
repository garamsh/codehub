//! A history with a merge, which landing does not make: its changesets are appended to the log
//! directly and queried by their identifiers.

use std::collections::BTreeMap;

use crate::contract::{Deployment, Repo};
use app::domain::source::address::Address;
use app::domain::source::changeset::{Change, Changeset};
use app::domain::source::file::{File, FileKind};
use app::port::driven::source::changeset_log::ChangesetLog;

/// Appends a changeset by `author` at `timestamp` that sets each `(path, content)`.
pub(crate) async fn append<H: Deployment>(
    repo: &Repo<'_, H>,
    parents: &[Address],
    author: &str,
    timestamp: i64,
    files: &[(&str, &str)],
) -> Address {
    let mut changes = BTreeMap::new();
    for (path, content) in files {
        let file = File {
            chunked: false,
            kind: FileKind::Regular,
            content: repo.upload(content).await,
        };
        changes.insert(path.parse().unwrap(), Change::File(file));
    }
    let changeset = Changeset {
        parents: parents.to_vec(),
        author: author.to_owned(),
        timestamp,
        message: author.to_owned(),
        changes,
    };
    repo.harness.log().append(repo.id, changeset).await.unwrap()
}

/// The changesets of a two-parent merge of the file `f`.
pub(crate) struct Merged {
    pub(crate) base: Address,
    pub(crate) left: Address,
    pub(crate) right: Address,
    pub(crate) merge: Address,
}

/// `base` at 10; `left` and `right` on it, each changing one line of `f`; and `merge`, at 40, of
/// the two in that order, which takes both lines and adds one. Each is authored under its name.
pub(crate) async fn merged<H: Deployment>(
    repo: &Repo<'_, H>,
    left_timestamp: i64,
    right_timestamp: i64,
) -> Merged {
    let base = append(repo, &[], "base", 10, &[("f", "a\nb\nc\n")]).await;
    let left = append(repo, &[base], "left", left_timestamp, &[("f", "A\nb\nc\n")]).await;
    let right = append(
        repo,
        &[base],
        "right",
        right_timestamp,
        &[("f", "a\nb\nC\n")],
    )
    .await;
    let merge = append(repo, &[left, right], "merge", 40, &[("f", "A\nb\nC\nm\n")]).await;
    Merged {
        base,
        left,
        right,
        merge,
    }
}
