//! Writes check definitions as the text of `.codehub/checks.toml`, in the form [`super`] reads
//! (ADR 0104): the version line, then a `[[check]]` table per check, each optionally written
//! commented out, with comment lines above it.

use std::fmt::Write as _;

use app::domain::checks::check::{CheckDefinition, Pattern, Timeout};

use super::VERSION;

/// One check as it is written: its definition, the comment lines above its table, and whether the
/// table itself is commented out, so that reading the file leaves the check out.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct WrittenCheck {
    /// The check. Its folder is not written: the file is the folder's.
    pub definition: CheckDefinition,
    /// Lines written as comments above the table, without the `#`. A line break in one is written
    /// as the start of another comment line.
    pub comments: Vec<String>,
    /// Whether every line of the table is written behind `# `.
    pub commented_out: bool,
}

/// The text of a checks file holding `checks` in their order, after the comment lines `header`.
///
/// Reading the text back gives the definitions of the checks not commented out, each in the
/// folder the reader is given.
#[must_use]
pub fn write_checks(header: &[String], checks: &[WrittenCheck]) -> String {
    let mut text = String::new();
    for line in header {
        comment(&mut text, line);
    }
    let _ = writeln!(text, "version = {VERSION}");
    for check in checks {
        text.push('\n');
        for line in &check.comments {
            comment(&mut text, line);
        }
        let table = table(&check.definition);
        for line in table.lines() {
            if check.commented_out {
                if line.is_empty() {
                    text.push_str("#\n");
                } else {
                    let _ = writeln!(text, "# {line}");
                }
            } else {
                let _ = writeln!(text, "{line}");
            }
        }
    }
    text
}

/// Writes `line` as one comment line per line it holds.
fn comment(text: &mut String, line: &str) {
    for part in line.split('\n') {
        let part = part.trim_end();
        if part.is_empty() {
            text.push_str("#\n");
        } else {
            let _ = writeln!(text, "# {part}");
        }
    }
}

/// The `[[check]]` table of `definition`, leaving out each field that holds what the reader takes
/// where it is absent.
fn table(definition: &CheckDefinition) -> String {
    let mut text = String::from("[[check]]\n");
    let _ = writeln!(text, "name = {}", string(definition.name.as_str()));
    let _ = writeln!(text, "command = {}", string(definition.command.as_str()));
    if !definition.labels.is_empty() {
        let labels: Vec<String> = definition.labels.iter().map(ToString::to_string).collect();
        let _ = writeln!(text, "labels = {}", array(&labels));
    }
    if !definition.blocking {
        text.push_str("blocking = false\n");
    }
    if definition.timeout != Timeout::default_timeout() {
        let _ = writeln!(text, "timeout = {}", definition.timeout.seconds());
    }
    if definition.inputs != [Pattern::whole_folder()] {
        let inputs: Vec<String> = definition.inputs.iter().map(ToString::to_string).collect();
        let _ = writeln!(text, "inputs = {}", array(&inputs));
    }
    for (field, items) in [
        (
            "needs",
            definition
                .needs
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
        ),
        (
            "outputs",
            definition.outputs.iter().map(ToString::to_string).collect(),
        ),
        (
            "caches",
            definition.caches.iter().map(ToString::to_string).collect(),
        ),
    ] {
        if !items.is_empty() {
            let _ = writeln!(text, "{field} = {}", array(&items));
        }
    }
    text
}

/// `items` as a TOML array of strings on one line.
fn array(items: &[String]) -> String {
    let items: Vec<String> = items.iter().map(|item| string(item)).collect();
    format!("[{}]", items.join(", "))
}

/// `text` as a TOML string: a multi-line literal string where it spans lines and one can hold it,
/// and a basic string with escapes otherwise.
fn string(text: &str) -> String {
    let literal_fits = !text.contains("'''")
        && !text.ends_with('\'')
        && !text.starts_with('\n')
        && text
            .chars()
            .all(|character| matches!(character, '\n' | '\t') || !character.is_control());
    if text.contains('\n') && literal_fits {
        // The line break after the opening quotes is not part of the string.
        return format!("'''\n{text}'''");
    }
    let mut quoted = String::from("\"");
    for character in text.chars() {
        match character {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\t' => quoted.push_str("\\t"),
            '\r' => quoted.push_str("\\r"),
            control if control.is_control() => {
                let _ = write!(quoted, "\\u{:04X}", u32::from(control));
            }
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests;
