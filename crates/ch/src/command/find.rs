//! `find`: the paths of the repository's `main` (ADR 0062).

use std::io::Write;
use std::path::Path;

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use serde::Serialize;

use super::{Context, Session, print_json};
use crate::cli::Find;
use crate::failure::Failure;
use crate::wire::Kind;

/// `find --json`: the changeset listed and the files that matched, in path order.
#[derive(Serialize)]
struct FindOutput<'a> {
    changeset: &'a str,
    files: Vec<Found<'a>>,
}

#[derive(Serialize)]
struct Found<'a> {
    path: &'a str,
    kind: Kind,
    content: &'a str,
}

/// A path pattern in the gitignore syntax: it matches a path, or a directory above it.
struct Pattern(Gitignore);

impl Pattern {
    /// Refuses what the syntax would read as a negation, a comment or nothing, since each would
    /// silently match no path.
    fn parse(text: &str) -> Result<Self, Failure> {
        let refused = |reason: &str| Failure::Usage(format!("pattern {text:?}: {reason}"));
        if text.trim().is_empty() || text.starts_with(['!', '#']) {
            return Err(refused("is empty, or starts with `!` or `#`"));
        }
        let mut builder = GitignoreBuilder::new("");
        // `ignore` 0.4.35 reads an unclosed `[` as a literal by default; such a pattern silently
        // matches no path, so refuse it instead.
        builder.allow_unclosed_class(false);
        builder
            .add_line(None, text)
            .map_err(|error| refused(&error.to_string()))?;
        builder
            .build()
            .map(Self)
            .map_err(|error| refused(&error.to_string()))
    }

    fn matches(&self, path: &str) -> bool {
        let path = Path::new(path);
        // The matcher panics on a rooted path, which no repository path is.
        !path.has_root() && self.0.matched_path_or_any_parents(path, false).is_ignore()
    }
}

pub(super) async fn find(
    context: &Context,
    arguments: &Find,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let pattern = arguments
        .pattern
        .as_deref()
        .map(Pattern::parse)
        .transpose()?;
    let session = Session::open(context).await?;
    let repository = session.repository()?;
    let api = session.api(context);
    let head = api.reference(repository, "main").await?.changeset;
    let listed = api
        .files(repository, &head, arguments.prefix.trim_matches('/'))
        .await?
        .files;
    let found = listed.iter().filter(|file| {
        pattern
            .as_ref()
            .is_none_or(|pattern| pattern.matches(&file.path))
    });
    if json {
        return print_json(
            out,
            &FindOutput {
                changeset: &head,
                files: found
                    .map(|file| Found {
                        path: &file.path,
                        kind: file.kind,
                        content: &file.content,
                    })
                    .collect(),
            },
        );
    }
    for file in found {
        writeln!(out, "{}", file.path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_a_name_at_any_depth_a_slashed_pattern_from_the_root_and_a_directory() {
        let name = Pattern::parse("*.rs").unwrap();
        assert!(name.matches("a.rs") && name.matches("src/b/c.rs"));
        assert!(!name.matches("a.md"));
        let rooted = Pattern::parse("src/*.rs").unwrap();
        assert!(rooted.matches("src/a.rs"));
        assert!(!rooted.matches("other/src/a.rs"));
        assert!(Pattern::parse("docs").unwrap().matches("a/docs/b.md"));
    }

    #[test]
    fn refuses_a_pattern_that_would_silently_match_nothing() {
        assert!(Pattern::parse("a").is_ok());
        for text in ["", "  ", "!a", "#a", "a["] {
            assert!(
                matches!(Pattern::parse(text), Err(Failure::Usage(_))),
                "{text:?}"
            );
        }
    }
}
