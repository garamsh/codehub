//! The blame of a file version: which version introduced each of its lines (ADR 0081).

use gix_imara_diff::sources::byte_lines;
use gix_imara_diff::{Algorithm, Diff, InternedInput};

use crate::domain::ledger::merge::is_text;
use crate::domain::store::address::Address;

/// Consecutive lines that one file-version node introduced.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Run {
    /// The file-version node that introduced the lines.
    pub origin: Address,
    /// How many lines.
    pub lines: u32,
}

/// The origin of each line of a text file, run-length encoded; empty for an empty file.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Blame {
    runs: Vec<Run>,
}

impl Blame {
    /// The runs, in line order; no two neighbours share an origin.
    #[must_use]
    pub fn runs(&self) -> &[Run] {
        &self.runs
    }

    /// The origin of each line, in line order.
    pub fn lines(&self) -> impl Iterator<Item = Address> + '_ {
        self.runs
            .iter()
            .flat_map(|run| (0..run.lines).map(|_| run.origin))
    }
}

impl FromIterator<Run> for Blame {
    /// Joins neighbouring runs of one origin and drops empty ones.
    fn from_iter<T: IntoIterator<Item = Run>>(runs: T) -> Self {
        let mut joined: Vec<Run> = Vec::new();
        for run in runs.into_iter().filter(|run| run.lines > 0) {
            match joined.last_mut() {
                Some(last) if last.origin == run.origin => {
                    last.lines = last.lines.saturating_add(run.lines);
                }
                Some(_) | None => joined.push(run),
            }
        }
        Self { runs: joined }
    }
}

/// A previous version of a file: its content and its blame, `None` where it has none because it is
/// not text.
pub type Previous<'a> = Option<(&'a [u8], &'a Blame)>;

/// The blame of the file-version node `node` holding `content`, from its previous versions in
/// previous-list order; `None` where `content` is not text (ADR 0017).
///
/// `content` is diffed against each previous version with the landing merge's Histogram line diff.
/// A line takes the origin of the line it matches in the first previous version that matches it,
/// and a line none matches is `node`'s own.
#[must_use]
pub fn blame(node: Address, content: &[u8], previous: &[Previous<'_>]) -> Option<Blame> {
    if !is_text(content) {
        return None;
    }
    let mut origins: Vec<Option<Address>> = byte_lines(content).map(|_| None).collect();
    for (before, blamed) in previous.iter().flatten() {
        take_matched(&mut origins, before, content, blamed);
    }
    Some(
        origins
            .into_iter()
            .map(|origin| Run {
                origin: origin.unwrap_or(node),
                lines: 1,
            })
            .collect(),
    )
}

/// Gives each line of `after` that has no origin yet, and matches a line of `before`, that line's
/// origin in `blamed`.
fn take_matched(origins: &mut [Option<Address>], before: &[u8], after: &[u8], blamed: &Blame) {
    let input = InternedInput::new(before, after);
    let diff = Diff::compute(Algorithm::Histogram, &input);
    let theirs: Vec<Address> = blamed.lines().collect();
    // The next line of each side not yet passed; between two hunks the sides match line by line.
    let (mut from, mut to) = (0, 0);
    let end = (input.before.len(), input.after.len());
    let hunks = diff
        .hunks()
        .map(|hunk| {
            (
                hunk.before.start as usize..hunk.before.end as usize,
                hunk.after.start as usize..hunk.after.end as usize,
            )
        })
        .chain(std::iter::once((end.0..end.0, end.1..end.1)));
    for (removed, added) in hunks {
        let matched = origins.iter_mut().take(added.start).skip(to);
        for (origin, their) in matched.zip(theirs.iter().skip(from)) {
            origin.get_or_insert(*their);
        }
        (from, to) = (removed.end, added.end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str) -> Address {
        Address::of(name.as_bytes())
    }

    fn origins(blame: &Blame) -> Vec<Address> {
        blame.lines().collect()
    }

    #[test]
    fn runs_join_across_an_empty_run_between_them() {
        let run = |name, lines| Run {
            origin: node(name),
            lines,
        };

        let joined: Blame = [run("1", 1), run("2", 0), run("1", 2)]
            .into_iter()
            .collect();

        assert_eq!(joined.runs(), [run("1", 3)]);
    }

    #[test]
    fn a_first_version_is_blamed_on_itself() {
        let one = blame(node("1"), b"a\nb\n", &[]).unwrap();
        assert_eq!(
            one.runs(),
            [Run {
                origin: node("1"),
                lines: 2
            }]
        );
    }

    #[test]
    fn a_linear_history_blames_each_line_on_the_version_that_introduced_it() {
        let first = b"a\nb\nc\n";
        let one = blame(node("1"), first, &[]).unwrap();
        let second = b"a\nB\nc\n";
        let two = blame(node("2"), second, &[Some((first, &one))]).unwrap();
        let three = blame(node("3"), b"z\na\nB\n", &[Some((second, &two))]).unwrap();

        assert_eq!(origins(&three), [node("3"), node("1"), node("2")]);
    }

    #[test]
    fn a_merge_takes_lines_from_its_second_previous_version() {
        let base = b"a\nb\nc\n";
        let one = blame(node("1"), base, &[]).unwrap();
        let left_content = b"A\nb\nc\n";
        let left = blame(node("left"), left_content, &[Some((base, &one))]).unwrap();
        let right_content = b"a\nb\nC\n";
        let right = blame(node("right"), right_content, &[Some((base, &one))]).unwrap();

        let merged = blame(
            node("merge"),
            b"A\nb\nC\nm\n",
            &[Some((left_content, &left)), Some((right_content, &right))],
        )
        .unwrap();

        assert_eq!(
            origins(&merged),
            [node("left"), node("1"), node("right"), node("merge")]
        );
    }

    #[test]
    fn a_line_both_previous_versions_hold_takes_the_first_ones_origin() {
        let ours = blame(node("ours"), b"x\n", &[]).unwrap();
        let theirs = blame(node("theirs"), b"x\n", &[]).unwrap();
        let merged = blame(
            node("merge"),
            b"x\n",
            &[Some((b"x\n", &ours)), Some((b"x\n", &theirs))],
        )
        .unwrap();

        assert_eq!(origins(&merged), [node("ours")]);
    }

    #[test]
    fn a_binary_file_has_no_blame() {
        // Control: the same bytes without the NUL byte.
        assert!(blame(node("1"), b"ab\n", &[]).is_some());
        assert_eq!(blame(node("1"), b"a\0b\n", &[]), None);
    }

    #[test]
    fn a_previous_version_without_a_blame_gives_no_line() {
        let text = blame(node("2"), b"a\n", &[None]).unwrap();
        assert_eq!(origins(&text), [node("2")]);
    }
}
