//! `edit`: replaces exact text in one file of a draft, for a caller without a view (ADR 0062).

use std::collections::BTreeSet;
use std::io::Write;

use serde::Serialize;

use super::{Context, Session, print_json};
use crate::api::Api;
use crate::cli::Edit;
use crate::content::{Remote, Store, receive};
use crate::failure::Failure;
use crate::state::RepositoryRef;
use crate::view::View;
use crate::wire::{Kind, PathEntry, Precondition, StagedFile};

/// `edit --json`: what was staged.
#[derive(Serialize)]
struct EditOutput<'a> {
    path: &'a str,
    replacements: usize,
    content: &'a str,
}

/// A file as the draft holds it.
struct Held {
    kind: Kind,
    /// The address of its bytes, or of its chunk list where it is chunked, as the server named it.
    content: String,
    /// Whether the server keeps it as chunks.
    chunked: bool,
    bytes: Vec<u8>,
    /// The chunks of those bytes the server keeps.
    chunks: BTreeSet<[u8; 32]>,
}

impl Held {
    async fn receive(context: &Context, kind: Kind, remote: Remote<'_>) -> Result<Self, Failure> {
        let mut bytes = Vec::new();
        let identity = receive(&context.http, &context.cache, remote, &mut bytes).await?;
        let chunks = identity
            .list
            .iter()
            .flat_map(|list| list.chunks())
            .map(|chunk| chunk.digest)
            .collect();
        Ok(Self {
            kind,
            chunked: identity.chunked(),
            content: identity.content,
            bytes,
            chunks,
        })
    }
}

/// The file at `path` as `draft` holds it, opening the draft where it does not exist: the draft's
/// change where it has one, and the base's file otherwise.
async fn held(
    context: &Context,
    api: &Api<'_>,
    repository: &RepositoryRef,
    draft: &str,
    path: &str,
) -> Result<Held, Failure> {
    let missing = || Failure::Denied(format!("the draft {draft} holds no file at {path}"));
    let workspace = api.open_workspace(repository, draft).await?;
    if let Some(change) = workspace.changes.iter().find(|change| change.path == path) {
        let grant = change.download.as_ref().ok_or_else(missing)?;
        let remote = Remote {
            download: grant,
            content: change.content.as_deref(),
            chunked: change.chunked,
            chunks: &change.chunks,
        };
        return Held::receive(context, change.kind, remote).await;
    }
    let base = workspace.base.ok_or_else(missing)?;
    let listed = api.files(repository, &base, path).await?.files;
    let file = listed
        .iter()
        .find(|file| file.path == path)
        .ok_or_else(missing)?;
    let remote = Remote {
        download: &file.download,
        content: Some(&file.content),
        chunked: file.chunked,
        chunks: &file.chunks,
    };
    Held::receive(context, file.kind, remote).await
}

/// `text` with `old` replaced by `new`, and how many occurrences were: exactly one, or with `all`
/// every one of at least one.
fn replace(text: &str, old: &str, new: &str, all: bool) -> Result<(String, usize), Failure> {
    match text.matches(old).count() {
        0 => Err(Failure::Other(
            "--old does not occur in the file".to_owned(),
        )),
        count if count > 1 && !all => Err(Failure::Other(format!(
            "--old occurs {count} times; make it longer or pass --all"
        ))),
        count => Ok((text.replace(old, new), count)),
    }
}

pub(super) async fn edit(
    context: &Context,
    arguments: &Edit,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    if let Some(view) = View::find(&std::env::current_dir()?)? {
        return Err(Failure::Usage(format!(
            "edit is for a caller without a view, and this is inside the view at {}; edit its files directly",
            view.root.display()
        )));
    }
    if arguments.old.is_empty() || arguments.old == arguments.new {
        return Err(Failure::Usage(
            "--old must not be empty, and --new must differ from it".to_owned(),
        ));
    }
    let session = Session::open(context).await?;
    let repository = session.repository()?;
    let api = session.api(context);
    let path = arguments.path.as_str();
    let file = held(context, &api, repository, &arguments.draft, path).await?;
    let text = String::from_utf8(file.bytes)
        .map_err(|_| Failure::Other(format!("{path} is not UTF-8 text")))?;
    let (edited, replacements) = replace(&text, &arguments.old, &arguments.new, arguments.all)?;
    let bytes = edited.into_bytes();
    let mut store = Store::new(context, &api, repository, &arguments.draft);
    // The stage is recorded only where the draft still holds the file as it was read, so a change
    // recorded to it in between is refused, with exit 4, instead of overwritten (ADR 0103).
    let read = PathEntry {
        kind: file.kind,
        chunked: file.chunked,
        content: file.content.clone(),
    };
    let identity = store.add_bytes(&bytes, file.chunks)?;
    store.send().await?;
    let staged = StagedFile {
        kind: file.kind,
        chunked: identity.chunked(),
        content: identity.content,
        preconditions: vec![Precondition::Path {
            path: path.to_owned(),
            entry: Some(read),
        }],
    };
    api.stage(repository, &arguments.draft, path, &staged)
        .await?;
    if json {
        print_json(
            out,
            &EditOutput {
                path,
                replacements,
                content: &staged.content,
            },
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_one_occurrence_or_with_all_every_one() {
        assert_eq!(
            replace("a b", "b", "c", false).unwrap(),
            ("a c".to_owned(), 1)
        );
        assert_eq!(
            replace("b b", "b", "c", true).unwrap(),
            ("c c".to_owned(), 2)
        );
    }

    #[test]
    fn refuses_text_that_is_absent_or_ambiguous() {
        assert!(replace("a", "b", "c", true).is_err());
        assert!(replace("b b", "b", "c", false).is_err());
    }
}
